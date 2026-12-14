//! Validated, backend-neutral runtime read execution.
//!
//! Every executable request is derived from fingerprint-bound runtime schema
//! handles. Physical identifiers and SQL fragments never enter the public
//! request model.

use std::collections::{BTreeSet, HashSet};
use std::error::Error as StdError;
use std::fmt;

use super::{
    CollectionId, DatabaseBackend, DbAuthContext, FieldId, OrmBackend, RelationCardinality,
    RuntimeCollectionHandle, RuntimeFieldHandle, RuntimeOrderDirection, RuntimeProjection,
    RuntimeRecord, RuntimeRecordError, RuntimeRelationHandle, RuntimeRowDecoder, RuntimeValue,
    RuntimeValueKind, SchemaFingerprint, SqlDialect, SqlValue, ValidatedRuntimeSchema,
};
use crate::graphql::pagination::exact_float;

mod checked;
pub use checked::*;

const RUNTIME_CURSOR_PREFIX: &str = "gormrq1.";

/// Stable category for runtime query validation, cursor, decoding, and execution failures.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeQueryErrorCode {
    /// A handle belongs to another schema, or is stale or unknown in this one.
    InvalidHandle,
    /// A request is malformed, for example it orders by the same field twice or its page size
    /// does not fit.
    InvalidRequest,
    /// A filter is invalid: the field is not filterable, or a literal is `NULL` or of the wrong
    /// value kind.
    InvalidFilter,
    /// The operator is not defined for the field's value kind, for example ordered comparison
    /// on JSON or substring matching on a non-string.
    UnsupportedOperator,
    /// An order term uses a field that is not sortable or is a JSON field.
    UnsupportedOrder,
    /// The backend or its row decoder cannot run runtime reads. SQL Server is not supported.
    UnsupportedBackend,
    /// A configured [`RuntimeQueryLimits`] or [`RuntimeSearchLimits`] bound was exceeded or
    /// the page size is outside `1..=max_page_size`.
    ResourceLimit,
    /// A cursor is malformed, fails its checksum, or does not match this request's order or
    /// search.
    CursorInvalid,
    /// A well-formed cursor was issued for another schema or collection.
    CursorSchemaMismatch,
    /// A database row could not be decoded into the requested runtime values.
    Decode,
    /// The database returned an error while the read ran. The underlying error is retained as
    /// the source and never shown in the message.
    BackendExecution,
    /// The collection declares no search, or the search input is empty or
    /// malformed.
    InvalidSearch,
    /// A stored order key cannot fit within the cursor byte bound.
    CursorKeyTooLarge,
}

impl RuntimeQueryErrorCode {
    /// The `snake_case` spelling used in serialization and in the error's message.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidHandle => "invalid_handle",
            Self::InvalidRequest => "invalid_request",
            Self::InvalidFilter => "invalid_filter",
            Self::UnsupportedOperator => "unsupported_operator",
            Self::UnsupportedOrder => "unsupported_order",
            Self::UnsupportedBackend => "unsupported_backend",
            Self::ResourceLimit => "resource_limit",
            Self::CursorInvalid => "cursor_invalid",
            Self::CursorSchemaMismatch => "cursor_schema_mismatch",
            Self::Decode => "decode",
            Self::BackendExecution => "backend_execution",
            Self::InvalidSearch => "invalid_search",
            Self::CursorKeyTooLarge => "cursor_key_too_large",
        }
    }
}

/// Safe runtime query error. SQL, physical identifiers, cursor contents, and values are redacted.
pub struct RuntimeQueryError {
    code: RuntimeQueryErrorCode,
    detail: Option<&'static str>,
    collection: Option<CollectionId>,
    field: Option<FieldId>,
    source: Option<Box<dyn StdError + Send + Sync + 'static>>,
}

impl RuntimeQueryError {
    /// Stable public detail, when a more specific refusal is available.
    pub const fn detail(&self) -> Option<&'static str> {
        self.detail
    }

    fn cursor_key_too_large() -> Self {
        let mut error = Self::new(RuntimeQueryErrorCode::CursorKeyTooLarge);
        error.detail = Some("cursor_key_too_large");
        error
    }

    fn new(code: RuntimeQueryErrorCode) -> Self {
        Self {
            code,
            detail: None,
            collection: None,
            field: None,
            source: None,
        }
    }

    fn collection(mut self, value: &CollectionId) -> Self {
        self.collection = Some(value.clone());
        self
    }

    fn field(mut self, value: &RuntimeFieldHandle) -> Self {
        self.collection = Some(value.collection_id().clone());
        self.field = Some(value.id().clone());
        self
    }

    fn source(mut self, value: impl StdError + Send + Sync + 'static) -> Self {
        self.source = Some(Box::new(value));
        self
    }

    /// The stable machine-usable category.
    pub const fn code(&self) -> RuntimeQueryErrorCode {
        self.code
    }
    /// The collection the failure concerns, when known.
    pub fn collection_id(&self) -> Option<&CollectionId> {
        self.collection.as_ref()
    }
    /// The field the failure concerns, when known.
    pub fn field_id(&self) -> Option<&FieldId> {
        self.field.as_ref()
    }
}

impl fmt::Debug for RuntimeQueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuntimeQueryError")
            .field("code", &self.code)
            .field("collection", &self.collection)
            .field("field", &self.field)
            .field("source", &self.source.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

impl fmt::Display for RuntimeQueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "runtime query error: {}", self.code.as_str())
    }
}

impl StdError for RuntimeQueryError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &(dyn StdError + 'static))
    }
}

impl From<RuntimeRecordError> for RuntimeQueryError {
    fn from(value: RuntimeRecordError) -> Self {
        Self::new(RuntimeQueryErrorCode::Decode).source(value)
    }
}

/// Hard validation limits applied before rendering or database I/O.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeQueryLimits {
    /// Deepest nesting of `and`/`or`/`not` allowed in a predicate. Default 16.
    pub max_predicate_depth: usize,
    /// Most nodes allowed in one predicate. Default 256.
    pub max_predicate_nodes: usize,
    /// Most values in one `in` / `not in` list. Default 100.
    pub max_values_per_list: usize,
    /// Most bound SQL parameters one request may use, counting predicate, search and cursor
    /// values. Default 999.
    pub max_bind_parameters: usize,
    /// Most order terms, including primary-key tie-breakers added by validation. Default 16.
    pub max_order_terms: usize,
    /// Most fields in one projection. Default 128.
    pub max_projection_fields: usize,
    /// Page size used by the runtime GraphQL layer when a client supplies none. Not checked by
    /// this module's read validation. Default 50.
    pub default_page_size: u32,
    /// Largest page size a read may request, as a number of edges. Default 100.
    pub max_page_size: u32,
    /// Largest decoded cursor payload in bytes; encoded cursors may be twice as long plus the
    /// prefix. Default 16 KiB (16 384).
    pub max_cursor_bytes: usize,
    /// Most values one cursor may carry. The effective order must not exceed it. Default 32.
    pub max_cursor_values: usize,
}

impl Default for RuntimeQueryLimits {
    fn default() -> Self {
        Self {
            max_predicate_depth: 16,
            max_predicate_nodes: 256,
            max_values_per_list: 100,
            max_bind_parameters: 999,
            max_order_terms: 16,
            max_projection_fields: 128,
            default_page_size: 50,
            max_page_size: 100,
            max_cursor_bytes: 16 * 1024,
            max_cursor_values: 32,
        }
    }
}

/// Bounds of one runtime search input, checked before any database I/O.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RuntimeSearchLimits {
    /// Longest accepted query text in bytes; 256 by default.
    pub max_query_bytes: usize,
    /// Most accepted whitespace-separated query tokens; 32 by default.
    pub max_query_tokens: usize,
}

impl Default for RuntimeSearchLimits {
    fn default() -> Self {
        Self {
            max_query_bytes: 256,
            max_query_tokens: 32,
        }
    }
}

impl RuntimeSearchLimits {
    /// Bounds with the given query byte and token limits.
    #[must_use]
    pub const fn new(max_query_bytes: usize, max_query_tokens: usize) -> Self {
        Self {
            max_query_bytes,
            max_query_tokens,
        }
    }
}

/// The scoring function bound into relevance-ordered cursors: per-document
/// weighted scores on both backends (SQLite weighted phrase-instance counts,
/// PostgreSQL `ts_rank_cd`).
const SEARCH_RANKING: &str = "document-only-v1";

/// A validated full-text search of one runtime collection.
#[derive(Clone)]
pub struct RuntimeSearchRequest {
    schema: SchemaFingerprint,
    collection: CollectionId,
    input: crate::graphql::filters::SearchInput,
    language: String,
    remove_diacritics: bool,
    min_token_len: usize,
    key_column: String,
    helper_key: String,
    helper_score: String,
    /// Order results by relevance before the read's order terms.
    rank: bool,
}

impl fmt::Debug for RuntimeSearchRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuntimeSearchRequest")
            .field("collection", &self.collection)
            .field("query", &"[redacted]")
            .field("rank", &self.rank)
            .finish()
    }
}

impl RuntimeSearchRequest {
    /// The search text, exactly as supplied.
    pub fn query(&self) -> &str {
        &self.input.query
    }

    /// Whether results are ordered by relevance first.
    pub fn ranks(&self) -> bool {
        self.rank
    }

    /// The requested mode; `Plain` when the input names none.
    pub fn mode(&self) -> crate::graphql::filters::SearchMode {
        self.input.mode.unwrap_or_default()
    }

    /// The requested minimum score, if any.
    pub fn min_score(&self) -> Option<f64> {
        self.input.min_score
    }

    /// A stable digest binding a cursor to this exact search.
    ///
    /// A relevance-ordered cursor carries a score as its leading keyset value,
    /// so its digest also names the scoring function. A cursor scored by an
    /// earlier function (SQLite `bm25` before 0.91.0) is then refused instead
    /// of seeking with an incomparable score.
    fn binding(&self) -> String {
        let mode = self.input.mode.unwrap_or_default();
        let inputs = (
            &self.input.query,
            format!("{mode:?}"),
            self.input.min_score.map(f64::to_bits),
            self.rank,
        );
        let text = if self.rank {
            serde_json::to_string(&(inputs, SEARCH_RANKING))
        } else {
            serde_json::to_string(&inputs)
        };
        fnv(text.expect("search inputs serialize").as_bytes())
    }

    /// The document text a search compares against, folded like the query.
    fn query_text(&self) -> String {
        if self.remove_diacritics {
            fold_diacritics(&self.input.query)
        } else {
            self.input.query.clone()
        }
    }
}

/// Strip combining marks after canonical decomposition, so `Māori` reads as
/// `Maori`.
pub(crate) fn fold_diacritics(text: &str) -> String {
    use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};
    text.nfd()
        .filter(|character| !is_combining_mark(*character))
        .collect()
}

/// Frozen scalar operator set for the first runtime-query version.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RuntimeScalarOperator {
    /// Equal. Not defined for JSON.
    Eq,
    /// Not equal. Not defined for JSON.
    Ne,
    /// Less than. Defined for integer, float, date-time, string and decimal fields.
    Lt,
    /// Less than or equal. Same kinds as [`Self::Lt`].
    Lte,
    /// Greater than. Same kinds as [`Self::Lt`].
    Gt,
    /// Greater than or equal. Same kinds as [`Self::Lt`].
    Gte,
    /// Substring match. String fields only.
    Contains,
    /// Prefix match. String fields only.
    StartsWith,
    /// Suffix match. String fields only.
    EndsWith,
}

/// Membership operator for bounded value lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RuntimeListOperator {
    /// Value is one of the listed values. An empty list matches nothing.
    In,
    /// Value is none of the listed values. An empty list matches everything.
    NotIn,
}

#[derive(Clone, Debug)]
enum PredicateExpr {
    Constant(bool),
    IsNull {
        field: RuntimeFieldHandle,
        is_null: bool,
    },
    Compare {
        field: RuntimeFieldHandle,
        op: RuntimeScalarOperator,
        value: RuntimeValue,
    },
    List {
        field: RuntimeFieldHandle,
        op: RuntimeListOperator,
        values: Vec<RuntimeValue>,
    },
    Between {
        field: RuntimeFieldHandle,
        low: RuntimeValue,
        high: RuntimeValue,
    },
    And(Vec<PredicateExpr>),
    Or(Vec<PredicateExpr>),
    Not(Box<PredicateExpr>),
    /// Correlated `EXISTS` over a relation. `grant` is the target layer's host row
    /// restriction and is always applied inside the subquery.
    Relation {
        relation: RuntimeRelationHandle,
        quantifier: RuntimeRelationQuantifier,
        grant: Box<PredicateExpr>,
        filter: Box<PredicateExpr>,
    },
}

/// Quantifier of a relation predicate. `Is`/`IsNot` apply to to-one relations,
/// `Some`/`None`/`Every` to to-many relations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum RuntimeRelationQuantifier {
    /// The related record exists, is visible under the target grant and matches.
    Is,
    /// No related record is visible under the target grant and matches.
    IsNot,
    /// At least one visible related record matches.
    Some,
    /// No visible related record matches.
    None,
    /// Every visible related record matches (true when there are none).
    Every,
}
impl RuntimeRelationQuantifier {
    /// Stable GraphQL input name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Is => "is",
            Self::IsNot => "isNot",
            Self::Some => "some",
            Self::None => "none",
            Self::Every => "every",
        }
    }
    /// Whether the quantifier applies to a relation of this cardinality.
    pub const fn applies_to(self, cardinality: RelationCardinality) -> bool {
        match cardinality {
            RelationCardinality::One => matches!(self, Self::Is | Self::IsNot),
            RelationCardinality::Many => matches!(self, Self::Some | Self::None | Self::Every),
        }
    }
}

/// Owned validated predicate bound to one schema fingerprint and collection.
#[derive(Clone)]
pub struct RuntimePredicate {
    schema: SchemaFingerprint,
    collection: CollectionId,
    expr: PredicateExpr,
    nodes: usize,
    depth: usize,
    binds: usize,
}

impl fmt::Debug for RuntimePredicate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuntimePredicate")
            .field("schema", &self.schema)
            .field("collection", &self.collection)
            .field("expression", &"[redacted]")
            .finish()
    }
}

impl RuntimePredicate {
    // The point-read request can apply stricter limits than the constructors
    // that produced its predicates. This does not reconstruct folded intent.
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    pub(super) fn key_read_budget(
        &self,
        limits: RuntimeQueryLimits,
    ) -> Option<(usize, usize, usize)> {
        if self.nodes > limits.max_predicate_nodes
            || self.depth > limits.max_predicate_depth
            || self.binds > limits.max_bind_parameters
        {
            return None;
        }
        let mut pending = vec![&self.expr];
        while let Some(expr) = pending.pop() {
            match expr {
                PredicateExpr::List { values, .. } if values.len() > limits.max_values_per_list => {
                    return None;
                }
                PredicateExpr::And(children) | PredicateExpr::Or(children) => {
                    pending.extend(children)
                }
                PredicateExpr::Not(child) => pending.push(child),
                PredicateExpr::Relation { grant, filter, .. } => {
                    pending.push(grant);
                    pending.push(filter);
                }
                _ => {}
            }
        }
        Some((self.nodes, self.depth, self.binds))
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    pub(super) fn validate_for_key_read(
        &self,
        schema: &ValidatedRuntimeSchema,
        collection: &RuntimeCollectionHandle,
    ) -> bool {
        fn valid(
            expr: &PredicateExpr,
            schema: &ValidatedRuntimeSchema,
            collection: &RuntimeCollectionHandle,
        ) -> bool {
            match expr {
                PredicateExpr::Constant(_) => true,
                PredicateExpr::IsNull { field, .. }
                | PredicateExpr::Compare { field, .. }
                | PredicateExpr::List { field, .. }
                | PredicateExpr::Between { field, .. } => schema
                    .resolve_field(collection, field.id())
                    .is_ok_and(|current| &current == field && field.filterable()),
                PredicateExpr::And(children) | PredicateExpr::Or(children) => children
                    .iter()
                    .all(|child| valid(child, schema, collection)),
                PredicateExpr::Not(child) => valid(child, schema, collection),
                PredicateExpr::Relation {
                    relation,
                    grant,
                    filter,
                    ..
                } => {
                    schema
                        .resolve_relation(collection, relation.id())
                        .is_ok_and(|current| &current == relation)
                        && valid(grant, schema, relation.target())
                        && valid(filter, schema, relation.target())
                }
            }
        }
        valid(&self.expr, schema, collection)
    }

    // SQL Server's BIN2 orders `nvarchar` by UTF-16 code unit rather than Unicode
    // code point (supplementary characters sort differently from Rust, PostgreSQL
    // `C`, and SQLite `BINARY`), so refuse string range comparisons loudly.
    // SQL Server's CHARINDEX also truncates its search operand to 8,000
    // characters and cannot search for U+0000 under Windows collations.
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    pub(super) fn mssql_predicate_supported(&self) -> bool {
        fn supported(expr: &PredicateExpr) -> bool {
            match expr {
                PredicateExpr::Compare {
                    field,
                    op:
                        RuntimeScalarOperator::Lt
                        | RuntimeScalarOperator::Lte
                        | RuntimeScalarOperator::Gt
                        | RuntimeScalarOperator::Gte,
                    ..
                }
                | PredicateExpr::Between { field, .. }
                    if field.value_kind() == RuntimeValueKind::String =>
                {
                    false
                }
                PredicateExpr::Compare {
                    op:
                        RuntimeScalarOperator::Contains
                        | RuntimeScalarOperator::StartsWith
                        | RuntimeScalarOperator::EndsWith,
                    value: RuntimeValue::String(value),
                    ..
                } => !value.contains('\0') && value.encode_utf16().take(8001).count() <= 8000,
                PredicateExpr::And(children) | PredicateExpr::Or(children) => {
                    children.iter().all(supported)
                }
                PredicateExpr::Not(inner) => supported(inner),
                PredicateExpr::Relation { grant, filter, .. } => {
                    supported(grant) && supported(filter)
                }
                _ => true,
            }
        }
        supported(&self.expr)
    }

    /// Fields whose values affect this predicate, for independent host authorization.
    pub fn referenced_fields(&self) -> Vec<&RuntimeFieldHandle> {
        fn visit<'a>(expr: &'a PredicateExpr, fields: &mut Vec<&'a RuntimeFieldHandle>) {
            match expr {
                PredicateExpr::Constant(_) => {}
                PredicateExpr::IsNull { field, .. }
                | PredicateExpr::Compare { field, .. }
                | PredicateExpr::List { field, .. }
                | PredicateExpr::Between { field, .. } => {
                    if !fields.contains(&field) {
                        fields.push(field);
                    }
                }
                PredicateExpr::And(nodes) | PredicateExpr::Or(nodes) => {
                    for node in nodes {
                        visit(node, fields);
                    }
                }
                PredicateExpr::Not(node) => visit(node, fields),
                // Only this collection's correlation keys; target fields belong to
                // the target layer and its own authorization.
                PredicateExpr::Relation { relation, .. } => {
                    for (source, _) in relation.key_pairs() {
                        if !fields.contains(&source) {
                            fields.push(source);
                        }
                    }
                }
            }
        }
        let mut fields = Vec::new();
        visit(&self.expr, &mut fields);
        fields
    }
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    pub(crate) fn mutation_bind_count(&self, backend: DatabaseBackend) -> usize {
        // Count emitted values, not logical operands or placeholder occurrences.
        // Dialects may duplicate a value (SQLite suffixes) or reference one native
        // slot repeatedly (PostgreSQL). Keep preflight coupled to execution rendering.
        let mut values = Vec::new();
        self.render(backend, &mut values);
        values.len()
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    pub(crate) fn check_mutation_limits(
        &self,
        limits: super::RuntimeMutationLimits,
    ) -> Result<(), super::RuntimeMutationError> {
        if self.nodes > limits.query.max_predicate_nodes
            || self.depth > limits.query.max_predicate_depth
            || self.binds > limits.query.max_bind_parameters
        {
            return Err(super::RuntimeMutationError::new(
                super::RuntimeMutationErrorCode::LimitExceeded,
            ));
        }
        fn visit(
            expr: &PredicateExpr,
            limits: super::RuntimeMutationLimits,
            bytes: &mut usize,
        ) -> Result<(), super::RuntimeMutationError> {
            use super::{RuntimeMutationError, RuntimeMutationErrorCode};
            let mut check = |field: &RuntimeFieldHandle, value: &RuntimeValue| {
                super::runtime_mutation::check_value(field, value, limits)?;
                let size = serde_json::to_vec(value)
                    .map_err(|_| RuntimeMutationError::new(RuntimeMutationErrorCode::InvalidInput))?
                    .len();
                *bytes = bytes
                    .checked_add(size)
                    .filter(|n| *n <= limits.max_record_bytes)
                    .ok_or_else(|| {
                        RuntimeMutationError::new(RuntimeMutationErrorCode::LimitExceeded)
                    })?;
                Ok::<_, RuntimeMutationError>(())
            };
            match expr {
                PredicateExpr::Constant(_) | PredicateExpr::IsNull { .. } => {}
                PredicateExpr::Compare { field, value, .. } => check(field, value)?,
                PredicateExpr::List { field, values, .. } => {
                    if values.len() > limits.query.max_values_per_list {
                        return Err(RuntimeMutationError::new(
                            RuntimeMutationErrorCode::LimitExceeded,
                        ));
                    }
                    for value in values {
                        check(field, value)?;
                    }
                }
                PredicateExpr::Between { field, low, high } => {
                    check(field, low)?;
                    check(field, high)?;
                }
                PredicateExpr::And(nodes) | PredicateExpr::Or(nodes) => {
                    for node in nodes {
                        visit(node, limits, bytes)?;
                    }
                }
                PredicateExpr::Not(node) => visit(node, limits, bytes)?,
                PredicateExpr::Relation { grant, filter, .. } => {
                    visit(grant, limits, bytes)?;
                    visit(filter, limits, bytes)?;
                }
            }
            Ok(())
        }
        visit(&self.expr, limits, &mut 0)?;
        Ok(())
    }

    pub(crate) fn belongs_to(&self, schema: &SchemaFingerprint, collection: &CollectionId) -> bool {
        &self.schema == schema && &self.collection == collection
    }

    pub(crate) fn render(&self, backend: DatabaseBackend, values: &mut Vec<SqlValue>) -> String {
        render_expr(backend, &self.expr, values)
    }

    /// Render for a FROM item aliased `row` (already quoted): relation
    /// predicates correlate with `row` instead of the collection's bare table
    /// name, which the alias hides.
    pub(crate) fn render_for_alias(
        &self,
        backend: DatabaseBackend,
        values: &mut Vec<SqlValue>,
        row: &str,
    ) -> String {
        render_scoped(backend, &self.expr, values, Some(row), 0)
    }

    /// Physical tables this predicate's relation subqueries read, and the
    /// link tables they correlate through.
    #[cfg(feature = "runtime-graphql")]
    pub(crate) fn subquery_tables(&self) -> std::collections::BTreeSet<String> {
        fn visit(expr: &PredicateExpr, tables: &mut std::collections::BTreeSet<String>) {
            match expr {
                PredicateExpr::Relation {
                    relation,
                    grant,
                    filter,
                    ..
                } => {
                    tables.insert(relation.target().physical_table().to_owned());
                    if let Some(join) = relation.join() {
                        tables.insert(join.physical_table().to_owned());
                    }
                    visit(grant, tables);
                    visit(filter, tables);
                }
                PredicateExpr::And(nodes) | PredicateExpr::Or(nodes) => {
                    for node in nodes {
                        visit(node, tables);
                    }
                }
                PredicateExpr::Not(node) => visit(node, tables),
                _ => {}
            }
        }
        let mut tables = std::collections::BTreeSet::new();
        visit(&self.expr, &mut tables);
        tables
    }

    /// Whether this predicate contains a relation (correlated subquery) node.
    pub fn has_relation_filters(&self) -> bool {
        fn visit(expr: &PredicateExpr) -> bool {
            match expr {
                PredicateExpr::Relation { .. } => true,
                PredicateExpr::And(nodes) | PredicateExpr::Or(nodes) => nodes.iter().any(visit),
                PredicateExpr::Not(node) => visit(node),
                _ => false,
            }
        }
        visit(&self.expr)
    }
}

/// Explicit portable null placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeNullPlacement {
    /// `NULL` values sort before all other values.
    First,
    /// `NULL` values sort after all other values. Used for the primary-key tie-breakers.
    Last,
}

/// Caller-supplied order term. Validation resolves it into an executable order.
#[derive(Clone, Debug)]
pub struct RuntimeOrderInput {
    /// The field to order by; it must be sortable and not JSON.
    pub field: RuntimeFieldHandle,
    /// Ascending or descending.
    pub direction: RuntimeOrderDirection,
    /// Where `NULL` values sort.
    pub nulls: RuntimeNullPlacement,
}

/// One validated effective order term.
#[derive(Clone, Debug)]
pub struct RuntimeEffectiveOrderTerm {
    field: RuntimeFieldHandle,
    direction: RuntimeOrderDirection,
    nulls: RuntimeNullPlacement,
}

impl RuntimeEffectiveOrderTerm {
    /// The ordered field.
    pub fn field(&self) -> &RuntimeFieldHandle {
        &self.field
    }
    /// The sort direction.
    pub const fn direction(&self) -> RuntimeOrderDirection {
        self.direction
    }
    /// Where `NULL` values sort.
    pub const fn nulls(&self) -> RuntimeNullPlacement {
        self.nulls
    }
}

/// Validated deterministic total order including missing primary-key tie-breakers.
#[derive(Clone, Debug)]
pub struct RuntimeOrder {
    schema: SchemaFingerprint,
    collection: CollectionId,
    terms: Vec<RuntimeEffectiveOrderTerm>,
}

impl RuntimeOrder {
    /// The terms, in significance order: the caller's terms followed by primary-key tie-breakers
    /// for key fields the caller did not order by.
    pub fn terms(&self) -> &[RuntimeEffectiveOrderTerm] {
        &self.terms
    }

    pub(crate) fn belongs_to(&self, schema: &SchemaFingerprint, collection: &CollectionId) -> bool {
        &self.schema == schema && &self.collection == collection
    }
}

/// Bounded bidirectional keyset window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimePageRequest {
    /// The first `size` rows in the read's order, after a cursor.
    First {
        /// Number of edges requested, in `1..=max_page_size`.
        size: i64,
        /// Cursor of the edge to start after; `None` starts at the beginning.
        after: Option<String>,
    },
    /// The last `size` rows in the read's order, before a cursor.
    Last {
        /// Number of edges requested, in `1..=max_page_size`.
        size: i64,
        /// Cursor of the edge to end before; `None` ends at the end.
        before: Option<String>,
    },
}

impl RuntimePageRequest {
    /// A forward page of `size` edges starting after the cursor `after`, if any. `size` must be
    /// in `1..=max_page_size`.
    pub fn first(size: i64, after: Option<String>) -> Self {
        Self::First { size, after }
    }
    /// A backward page of `size` edges ending before the cursor `before`, if any. `size` must be
    /// in `1..=max_page_size`.
    pub fn last(size: i64, before: Option<String>) -> Self {
        Self::Last { size, before }
    }
}

/// Fully validated executable runtime read request.
#[derive(Clone)]
pub struct RuntimeReadRequest {
    schema: SchemaFingerprint,
    collection: RuntimeCollectionHandle,
    output_projection: RuntimeProjection,
    decode_projection: RuntimeProjection,
    predicate: Option<RuntimePredicate>,
    order: RuntimeOrder,
    page: RuntimePageRequest,
    include_total_count: bool,
    limits: RuntimeQueryLimits,
    search: Option<RuntimeSearchRequest>,
}

impl RuntimeReadRequest {
    /// Restrict this read to the rows matching `search`, and order them by
    /// relevance first when the search ranks.
    ///
    /// Filters, the host's grant predicate and this search are one SQL
    /// condition, so ranking and counting only see rows the read may return.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeQueryErrorCode::InvalidHandle`] for a search of another
    /// schema or collection.
    pub fn with_search(mut self, search: RuntimeSearchRequest) -> Result<Self, RuntimeQueryError> {
        if search.schema != self.schema || &search.collection != self.collection.id() {
            return Err(RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidHandle)
                .collection(self.collection.id()));
        }
        self.search = Some(search);
        Ok(self)
    }

    /// The search of this read, if any.
    pub fn search(&self) -> Option<&RuntimeSearchRequest> {
        self.search.as_ref()
    }
}

#[cfg(feature = "runtime-graphql")]
impl RuntimeReadRequest {
    pub(crate) fn validate_graphql_backend(
        &self,
        backend: DatabaseBackend,
    ) -> Result<(), RuntimeQueryError> {
        render_request(self, backend).map(|_| ())
    }
}

impl fmt::Debug for RuntimeReadRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuntimeReadRequest")
            .field("schema", &self.schema)
            .field("collection", self.collection.id())
            .field("projection_fields", &self.output_projection.fields().len())
            .field("predicate", &self.predicate.as_ref().map(|_| "[redacted]"))
            .field("order_terms", &self.order.terms.len())
            .field("page", &"[redacted]")
            .field("include_total_count", &self.include_total_count)
            .finish()
    }
}

/// One runtime connection edge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeEdge {
    /// The record.
    pub node: RuntimeRecord,
    /// Opaque cursor identifying this edge's position for the read's order.
    pub cursor: String,
    /// Relevance of this record to the read's search; none without a search.
    /// Comparable only within one backend.
    pub score: Option<RuntimeScore>,
}

/// A relevance score: finite, compared bit-for-bit inside one backend.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RuntimeScore(pub f64);

impl Eq for RuntimeScore {}

/// Complete runtime keyset page information.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimePageInfo {
    /// Whether a page follows. For a forward page, a further row existed; for a backward page,
    /// a `before` cursor was supplied.
    pub has_next_page: bool,
    /// Whether a page precedes. For a backward page, a further row existed; for a forward
    /// page, an `after` cursor was supplied (not that a row was checked to precede it).
    pub has_previous_page: bool,
    /// Cursor of the first edge, if any.
    pub start_cursor: Option<String>,
    /// Cursor of the last edge, if any.
    pub end_cursor: Option<String>,
}

/// Bounded runtime connection. Count is absent unless explicitly requested.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeConnection {
    /// The page's edges, in the read's order.
    pub edges: Vec<RuntimeEdge>,
    /// Paging information for the page.
    pub page_info: RuntimePageInfo,
    /// Total rows matching the read's filters and search, if the request asked for the count.
    pub total_count: Option<i64>,
}

fn limit_error(collection: &CollectionId) -> RuntimeQueryError {
    RuntimeQueryError::new(RuntimeQueryErrorCode::ResourceLimit).collection(collection)
}

fn check_handle(
    schema: &ValidatedRuntimeSchema,
    collection: &RuntimeCollectionHandle,
    field: &RuntimeFieldHandle,
) -> Result<(), RuntimeQueryError> {
    let current = schema
        .resolve_field(collection, field.id())
        .map_err(|error| {
            RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidHandle).source(error)
        })?;
    if &current != field {
        return Err(RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidHandle).field(field));
    }
    Ok(())
}

fn check_collection(
    schema: &ValidatedRuntimeSchema,
    collection: &RuntimeCollectionHandle,
) -> Result<(), RuntimeQueryError> {
    let current = schema
        .resolve_collection(collection.id())
        .map_err(|error| {
            RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidHandle).source(error)
        })?;
    if &current != collection {
        return Err(RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidHandle)
            .collection(collection.id()));
    }
    Ok(())
}

fn validate_literal(
    field: &RuntimeFieldHandle,
    value: &RuntimeValue,
) -> Result<(), RuntimeQueryError> {
    if matches!(value, RuntimeValue::Null) {
        return Err(RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidFilter).field(field));
    }
    if value.kind() != Some(field.value_kind()) {
        return Err(RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidFilter).field(field));
    }
    Ok(())
}

/// Kinds with ordered comparisons and ranges.
pub(crate) fn range_kind(kind: RuntimeValueKind) -> bool {
    matches!(
        kind,
        RuntimeValueKind::Integer
            | RuntimeValueKind::Float
            | RuntimeValueKind::DateTime
            | RuntimeValueKind::String
            | RuntimeValueKind::Decimal(_)
    )
}

fn compare_supported(kind: RuntimeValueKind, op: RuntimeScalarOperator) -> bool {
    use RuntimeScalarOperator as O;
    use RuntimeValueKind as K;
    match op {
        O::Eq | O::Ne => !matches!(kind, K::Json),
        O::Lt | O::Lte | O::Gt | O::Gte => range_kind(kind),
        O::Contains | O::StartsWith | O::EndsWith => matches!(kind, K::String),
    }
}

impl ValidatedRuntimeSchema {
    /// Construct a validated full-text search of `collection`.
    ///
    /// `rank` orders results by relevance, then by the read's order terms;
    /// pass false when the client supplied its own order.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeQueryErrorCode::InvalidSearch`] when the collection
    /// declares no search or the query has no searchable token or a non-finite
    /// minimum score, and [`RuntimeQueryErrorCode::ResourceLimit`] when the
    /// query exceeds `limits`.
    pub fn runtime_search_request(
        &self,
        collection: &RuntimeCollectionHandle,
        input: crate::graphql::filters::SearchInput,
        rank: bool,
        limits: RuntimeSearchLimits,
    ) -> Result<RuntimeSearchRequest, RuntimeQueryError> {
        check_collection(self, collection)?;
        let invalid = || {
            RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidSearch).collection(collection.id())
        };
        let definition = self
            .schema()
            .collections
            .iter()
            .find(|candidate| &candidate.id == collection.id())
            .ok_or_else(invalid)?;
        let search = definition.search.as_ref().ok_or_else(invalid)?;
        if input.query.len() > limits.max_query_bytes
            || input.query.split_whitespace().count() > limits.max_query_tokens
        {
            return Err(limit_error(collection.id()));
        }
        let min_token_len = usize::from(search.effective_min_token_len());
        if super::search::tokenize_search_text(&input.query, min_token_len).is_empty()
            || input.min_score.is_some_and(|score| !score.is_finite())
        {
            return Err(invalid());
        }
        let key = definition
            .fields
            .iter()
            .find(|field| Some(&field.id) == definition.primary_key.first())
            .ok_or_else(invalid)?;
        let helper_column = |base: &str| {
            let mut name = base.to_owned();
            let mut suffix = 0;
            while definition
                .fields
                .iter()
                .any(|field| field.physical_column == name)
            {
                suffix += 1;
                name = format!("{base}_{suffix}");
            }
            name
        };
        Ok(RuntimeSearchRequest {
            schema: self.fingerprint(),
            collection: collection.id().clone(),
            input,
            language: search.effective_language().to_string(),
            remove_diacritics: search.remove_diacritics,
            min_token_len,
            key_column: key.physical_column.clone(),
            helper_key: helper_column("__gom_search_key"),
            helper_score: helper_column("__gom_search_score"),
            rank,
        })
    }

    /// Construct a validated scalar predicate.
    pub fn runtime_compare(
        &self,
        collection: &RuntimeCollectionHandle,
        field: &RuntimeFieldHandle,
        op: RuntimeScalarOperator,
        value: RuntimeValue,
        limits: RuntimeQueryLimits,
    ) -> Result<RuntimePredicate, RuntimeQueryError> {
        check_handle(self, collection, field)?;
        if !field.filterable() {
            return Err(RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidFilter).field(field));
        }
        validate_literal(field, &value)?;
        if !compare_supported(field.value_kind(), op) {
            return Err(
                RuntimeQueryError::new(RuntimeQueryErrorCode::UnsupportedOperator).field(field),
            );
        }
        if limits.max_predicate_nodes < 1
            || limits.max_predicate_depth < 1
            || limits.max_bind_parameters < 1
        {
            return Err(limit_error(collection.id()));
        }
        Ok(RuntimePredicate {
            schema: self.fingerprint(),
            collection: collection.id().clone(),
            expr: PredicateExpr::Compare {
                field: field.clone(),
                op,
                value,
            },
            nodes: 1,
            depth: 1,
            binds: 1,
        })
    }

    /// Construct a validated SQL-null predicate for any field kind.
    pub fn runtime_is_null(
        &self,
        collection: &RuntimeCollectionHandle,
        field: &RuntimeFieldHandle,
        is_null: bool,
        limits: RuntimeQueryLimits,
    ) -> Result<RuntimePredicate, RuntimeQueryError> {
        check_handle(self, collection, field)?;
        if !field.filterable() {
            return Err(RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidFilter).field(field));
        }
        if limits.max_predicate_nodes < 1 || limits.max_predicate_depth < 1 {
            return Err(limit_error(collection.id()));
        }
        Ok(RuntimePredicate {
            schema: self.fingerprint(),
            collection: collection.id().clone(),
            expr: PredicateExpr::IsNull {
                field: field.clone(),
                is_null,
            },
            nodes: 1,
            depth: 1,
            binds: 0,
        })
    }

    /// Construct a validated bounded membership predicate. Empty `in` is false;
    /// empty `not_in` is true.
    pub fn runtime_list(
        &self,
        collection: &RuntimeCollectionHandle,
        field: &RuntimeFieldHandle,
        op: RuntimeListOperator,
        values: Vec<RuntimeValue>,
        limits: RuntimeQueryLimits,
    ) -> Result<RuntimePredicate, RuntimeQueryError> {
        check_handle(self, collection, field)?;
        if !field.filterable() {
            return Err(RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidFilter).field(field));
        }
        if matches!(field.value_kind(), RuntimeValueKind::Json) {
            return Err(
                RuntimeQueryError::new(RuntimeQueryErrorCode::UnsupportedOperator).field(field),
            );
        }
        if values.len() > limits.max_values_per_list || values.len() > limits.max_bind_parameters {
            return Err(limit_error(collection.id()));
        }
        for value in &values {
            validate_literal(field, value)?;
        }
        let expr = if values.is_empty() {
            PredicateExpr::Constant(matches!(op, RuntimeListOperator::NotIn))
        } else {
            PredicateExpr::List {
                field: field.clone(),
                op,
                values: values.clone(),
            }
        };
        Ok(RuntimePredicate {
            schema: self.fingerprint(),
            collection: collection.id().clone(),
            expr,
            nodes: 1,
            depth: 1,
            binds: values.len(),
        })
    }

    /// Construct a validated inclusive range predicate.
    pub fn runtime_between(
        &self,
        collection: &RuntimeCollectionHandle,
        field: &RuntimeFieldHandle,
        low: RuntimeValue,
        high: RuntimeValue,
        limits: RuntimeQueryLimits,
    ) -> Result<RuntimePredicate, RuntimeQueryError> {
        check_handle(self, collection, field)?;
        if !field.filterable() {
            return Err(RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidFilter).field(field));
        }
        if !range_kind(field.value_kind()) {
            return Err(
                RuntimeQueryError::new(RuntimeQueryErrorCode::UnsupportedOperator).field(field),
            );
        }
        validate_literal(field, &low)?;
        validate_literal(field, &high)?;
        if limits.max_bind_parameters < 2 {
            return Err(limit_error(collection.id()));
        }
        Ok(RuntimePredicate {
            schema: self.fingerprint(),
            collection: collection.id().clone(),
            expr: PredicateExpr::Between {
                field: field.clone(),
                low,
                high,
            },
            nodes: 1,
            depth: 1,
            binds: 2,
        })
    }

    fn runtime_combine(
        &self,
        collection: &RuntimeCollectionHandle,
        predicates: Vec<RuntimePredicate>,
        limits: RuntimeQueryLimits,
        is_and: bool,
    ) -> Result<RuntimePredicate, RuntimeQueryError> {
        check_collection(self, collection)?;
        let mut nodes = 1usize;
        let mut depth = 1usize;
        let mut binds = 0usize;
        let mut exprs = Vec::with_capacity(predicates.len());
        for predicate in predicates {
            if predicate.schema != self.fingerprint() || predicate.collection != *collection.id() {
                return Err(RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidHandle)
                    .collection(collection.id()));
            }
            nodes = nodes
                .checked_add(predicate.nodes)
                .ok_or_else(|| limit_error(collection.id()))?;
            binds = binds
                .checked_add(predicate.binds)
                .ok_or_else(|| limit_error(collection.id()))?;
            depth = depth.max(
                predicate
                    .depth
                    .checked_add(1)
                    .ok_or_else(|| limit_error(collection.id()))?,
            );
            exprs.push(predicate.expr);
        }
        if nodes > limits.max_predicate_nodes
            || depth > limits.max_predicate_depth
            || binds > limits.max_bind_parameters
        {
            return Err(limit_error(collection.id()));
        }
        let expr = if exprs.is_empty() {
            PredicateExpr::Constant(is_and)
        } else if is_and {
            PredicateExpr::And(exprs)
        } else {
            PredicateExpr::Or(exprs)
        };
        Ok(RuntimePredicate {
            schema: self.fingerprint(),
            collection: collection.id().clone(),
            expr,
            nodes,
            depth,
            binds,
        })
    }

    /// Structurally combine predicates with `AND`. Empty `AND` is true.
    pub fn runtime_and(
        &self,
        collection: &RuntimeCollectionHandle,
        predicates: Vec<RuntimePredicate>,
        limits: RuntimeQueryLimits,
    ) -> Result<RuntimePredicate, RuntimeQueryError> {
        self.runtime_combine(collection, predicates, limits, true)
    }

    /// Structurally combine predicates with `OR`. Empty `OR` is false.
    pub fn runtime_or(
        &self,
        collection: &RuntimeCollectionHandle,
        predicates: Vec<RuntimePredicate>,
        limits: RuntimeQueryLimits,
    ) -> Result<RuntimePredicate, RuntimeQueryError> {
        self.runtime_combine(collection, predicates, limits, false)
    }

    /// Negate exactly one validated predicate.
    pub fn runtime_not(
        &self,
        collection: &RuntimeCollectionHandle,
        predicate: RuntimePredicate,
        limits: RuntimeQueryLimits,
    ) -> Result<RuntimePredicate, RuntimeQueryError> {
        if predicate.schema != self.fingerprint() || predicate.collection != *collection.id() {
            return Err(RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidHandle)
                .collection(collection.id()));
        }
        let nodes = predicate
            .nodes
            .checked_add(1)
            .ok_or_else(|| limit_error(collection.id()))?;
        let depth = predicate
            .depth
            .checked_add(1)
            .ok_or_else(|| limit_error(collection.id()))?;
        if nodes > limits.max_predicate_nodes || depth > limits.max_predicate_depth {
            return Err(limit_error(collection.id()));
        }
        Ok(RuntimePredicate {
            schema: self.fingerprint(),
            collection: collection.id().clone(),
            expr: PredicateExpr::Not(Box::new(predicate.expr)),
            nodes,
            depth,
            binds: predicate.binds,
        })
    }

    /// Construct a correlated relation predicate on `collection`, the relation's source.
    ///
    /// `filter` and `target_grant` are predicates on the relation's target collection.
    /// `target_grant` is the target layer's host read restriction (for example the
    /// row predicate of its read grant); `None` means every target row is visible.
    /// Both are applied inside the subquery, so a filter never matches, and thus
    /// never reveals, a related row the grant hides: hidden rows behave as absent.
    /// `Is`/`Some` render `EXISTS`, `IsNot`/`None` `NOT EXISTS`, and `Every` renders
    /// `NOT EXISTS` of a visible related row whose filter is not true.
    ///
    /// # Errors
    ///
    /// Rejects stale or foreign handles, a relation whose source is not
    /// `collection`, a quantifier that does not apply to the relation's
    /// cardinality, predicates of another collection, and node, depth or bind
    /// budgets exceeded by the combined tree.
    pub fn runtime_relation_filter(
        &self,
        collection: &RuntimeCollectionHandle,
        relation: &RuntimeRelationHandle,
        quantifier: RuntimeRelationQuantifier,
        filter: Option<RuntimePredicate>,
        target_grant: Option<RuntimePredicate>,
        limits: RuntimeQueryLimits,
    ) -> Result<RuntimePredicate, RuntimeQueryError> {
        check_collection(self, collection)?;
        let invalid = || {
            RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidHandle).collection(collection.id())
        };
        if relation.schema_fingerprint() != &self.fingerprint()
            || relation.source() != collection
            || relation.key_pairs().is_empty()
            || self
                .resolve_relation(collection, relation.id())
                .map_err(|e| invalid().source(e))?
                != *relation
        {
            return Err(invalid());
        }
        if !quantifier.applies_to(relation.cardinality()) {
            return Err(RuntimeQueryError::new(
                RuntimeQueryErrorCode::UnsupportedOperator,
            ));
        }
        let target = relation.target().id();
        let mut nodes = 1usize;
        let mut depth = 1usize;
        let mut binds = 0usize;
        let mut part =
            |predicate: Option<RuntimePredicate>| -> Result<PredicateExpr, RuntimeQueryError> {
                let Some(predicate) = predicate else {
                    return Ok(PredicateExpr::Constant(true));
                };
                if predicate.schema != self.fingerprint() || &predicate.collection != target {
                    return Err(invalid());
                }
                nodes = nodes
                    .checked_add(predicate.nodes)
                    .ok_or_else(|| limit_error(collection.id()))?;
                binds = binds
                    .checked_add(predicate.binds)
                    .ok_or_else(|| limit_error(collection.id()))?;
                depth = depth.max(
                    predicate
                        .depth
                        .checked_add(1)
                        .ok_or_else(|| limit_error(collection.id()))?,
                );
                Ok(predicate.expr)
            };
        let grant = part(target_grant)?;
        let filter = part(filter)?;
        if nodes > limits.max_predicate_nodes
            || depth > limits.max_predicate_depth
            || binds > limits.max_bind_parameters
        {
            return Err(limit_error(collection.id()));
        }
        Ok(RuntimePredicate {
            schema: self.fingerprint(),
            collection: collection.id().clone(),
            expr: PredicateExpr::Relation {
                relation: relation.clone(),
                quantifier,
                grant: Box::new(grant),
                filter: Box::new(filter),
            },
            nodes,
            depth,
            binds,
        })
    }

    /// Resolve a deterministic total runtime order. Missing primary-key fields
    /// are appended in declared key order.
    pub fn runtime_order(
        &self,
        collection: &RuntimeCollectionHandle,
        inputs: Option<Vec<RuntimeOrderInput>>,
        limits: RuntimeQueryLimits,
    ) -> Result<RuntimeOrder, RuntimeQueryError> {
        check_collection(self, collection)?;
        let metadata = self
            .schema()
            .collections
            .iter()
            .find(|item| item.id == *collection.id())
            .ok_or_else(|| {
                RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidHandle)
                    .collection(collection.id())
            })?;
        let supplied = match inputs {
            Some(values) => values,
            None => metadata
                .default_order
                .iter()
                .map(|term| {
                    let field = self
                        .resolve_field(collection, &term.field)
                        .map_err(|error| {
                            RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidHandle)
                                .source(error)
                        })?;
                    Ok(RuntimeOrderInput {
                        field,
                        direction: term.direction,
                        nulls: RuntimeNullPlacement::Last,
                    })
                })
                .collect::<Result<Vec<_>, RuntimeQueryError>>()?,
        };
        let mut seen = HashSet::new();
        let mut terms = Vec::new();
        for input in supplied {
            check_handle(self, collection, &input.field)?;
            if !input.field.sortable() || matches!(input.field.value_kind(), RuntimeValueKind::Json)
            {
                return Err(
                    RuntimeQueryError::new(RuntimeQueryErrorCode::UnsupportedOrder)
                        .field(&input.field),
                );
            }
            if !seen.insert(input.field.id().clone()) {
                return Err(
                    RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidRequest)
                        .field(&input.field),
                );
            }
            terms.push(RuntimeEffectiveOrderTerm {
                field: input.field,
                direction: input.direction,
                nulls: input.nulls,
            });
        }
        for id in &metadata.primary_key {
            if seen.insert(id.clone()) {
                let field = self.resolve_field(collection, id).map_err(|error| {
                    RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidHandle).source(error)
                })?;
                if !field.sortable() || matches!(field.value_kind(), RuntimeValueKind::Json) {
                    return Err(
                        RuntimeQueryError::new(RuntimeQueryErrorCode::UnsupportedOrder)
                            .field(&field),
                    );
                }
                terms.push(RuntimeEffectiveOrderTerm {
                    field,
                    direction: RuntimeOrderDirection::Asc,
                    nulls: RuntimeNullPlacement::Last,
                });
            }
        }
        if terms.is_empty()
            || terms.len() > limits.max_order_terms
            || terms.len() > limits.max_cursor_values
        {
            return Err(limit_error(collection.id()));
        }
        Ok(RuntimeOrder {
            schema: self.fingerprint(),
            collection: collection.id().clone(),
            terms,
        })
    }

    /// Create an executable bounded runtime read request.
    #[expect(
        clippy::too_many_arguments,
        reason = "maintain the public runtime read constructor"
    )]
    pub fn runtime_read_request(
        &self,
        collection: &RuntimeCollectionHandle,
        projection: &RuntimeProjection,
        predicate: Option<RuntimePredicate>,
        order: RuntimeOrder,
        page: RuntimePageRequest,
        include_total_count: bool,
        limits: RuntimeQueryLimits,
    ) -> Result<RuntimeReadRequest, RuntimeQueryError> {
        check_collection(self, collection)?;
        if projection.schema_fingerprint() != &self.fingerprint()
            || projection.collection().id() != collection.id()
            || order.schema != self.fingerprint()
            || order.collection != *collection.id()
        {
            return Err(RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidHandle)
                .collection(collection.id()));
        }
        if projection.fields().is_empty()
            || projection.fields().len() > limits.max_projection_fields
        {
            return Err(limit_error(collection.id()));
        }
        if let Some(filter) = &predicate
            && (filter.schema != self.fingerprint()
                || filter.collection != *collection.id()
                || filter.binds > limits.max_bind_parameters)
        {
            return Err(RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidHandle)
                .collection(collection.id()));
        }
        let (size, cursor) = match &page {
            RuntimePageRequest::First { size, after } => (*size, after),
            RuntimePageRequest::Last { size, before } => (*size, before),
        };
        if size <= 0
            || u32::try_from(size)
                .ok()
                .is_none_or(|value| value > limits.max_page_size)
        {
            return Err(limit_error(collection.id()));
        }
        let max_encoded_cursor = limits
            .max_cursor_bytes
            .checked_mul(2)
            .and_then(|value| value.checked_add(RUNTIME_CURSOR_PREFIX.len()))
            .ok_or_else(|| limit_error(collection.id()))?;
        if cursor
            .as_ref()
            .is_some_and(|value| value.len() > max_encoded_cursor)
        {
            return Err(limit_error(collection.id()));
        }
        let mut union = projection.fields().to_vec();
        let mut seen: BTreeSet<FieldId> = union.iter().map(|field| field.id().clone()).collect();
        for term in &order.terms {
            if seen.insert(term.field.id().clone()) {
                union.push(term.field.clone());
            }
        }
        let decode_projection = self
            .resolve_projection(collection, &union)
            .map_err(|error| {
                RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidHandle).source(error)
            })?;
        Ok(RuntimeReadRequest {
            schema: self.fingerprint(),
            collection: collection.clone(),
            output_projection: projection.clone(),
            decode_projection,
            predicate,
            order,
            page,
            include_total_count,
            limits,
            search: None,
        })
    }
}

/// The values of a runtime cursor as [`RuntimeValue`] writes them, except that a float
/// which JSON would not return exactly is text. See [`exact_float`].
pub(crate) mod cursor_values {
    use super::{RuntimeValue, exact_float};
    use crate::graphql::orm::RuntimeFloat;
    use serde::de::Error;

    struct Written<'a>(&'a RuntimeValue);
    impl serde::Serialize for Written<'_> {
        fn serialize<S: serde::Serializer>(&self, output: S) -> Result<S::Ok, S::Error> {
            if let RuntimeValue::Float(value) = self.0
                && let Some(text) = exact_float::text(value.get())
            {
                return output.serialize_newtype_variant("RuntimeValue", 3, "float", &text);
            }
            self.0.serialize(output)
        }
    }

    pub(crate) fn serialize<S: serde::Serializer>(
        values: &[RuntimeValue],
        output: S,
    ) -> Result<S::Ok, S::Error> {
        output.collect_seq(values.iter().map(Written))
    }

    pub(crate) fn deserialize<'de, D: serde::Deserializer<'de>>(
        input: D,
    ) -> Result<Vec<RuntimeValue>, D::Error> {
        let values = <Vec<serde_json::Value> as serde::Deserialize>::deserialize(input)?;
        values
            .into_iter()
            .map(
                |value| match value.get("float").filter(|float| float.is_string()) {
                    Some(float) => exact_float::read(float)
                        .and_then(|float| RuntimeFloat::new(float).ok())
                        .map(RuntimeValue::Float)
                        .ok_or_else(|| D::Error::custom("expected a finite number")),
                    None => serde_json::from_value(value).map_err(D::Error::custom),
                },
            )
            .collect()
    }
}

/// [`exact_float`] for the relevance of a ranked search.
mod cursor_score {
    use super::exact_float;

    pub(super) fn serialize<S: serde::Serializer>(
        score: &Option<f64>,
        output: S,
    ) -> Result<S::Ok, S::Error> {
        match score {
            Some(score) => exact_float::serialize(score, output),
            None => output.serialize_none(),
        }
    }

    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(
        input: D,
    ) -> Result<Option<f64>, D::Error> {
        let score = <Option<serde_json::Value> as serde::Deserialize>::deserialize(input)?;
        score
            .map(|score| {
                exact_float::read(&score)
                    .ok_or_else(|| serde::de::Error::custom("expected a number"))
            })
            .transpose()
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CursorEnvelope {
    version: u8,
    schema: SchemaFingerprint,
    collection: CollectionId,
    order: Vec<(FieldId, RuntimeOrderDirection, RuntimeNullPlacement)>,
    #[serde(with = "cursor_values")]
    values: Vec<RuntimeValue>,
    checksum: String,
    /// Digest of the search the cursor belongs to; absent without a search, so
    /// earlier cursors keep their exact bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    search: Option<String>,
    /// Relevance of the cursor's record when the search ranks.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "cursor_score"
    )]
    score: Option<f64>,
}

/// The checksummed cursor payload; search members are appended only when
/// present, so cursors without a search keep their exact checksum.
fn cursor_payload(
    version: u8,
    schema: &SchemaFingerprint,
    collection: &CollectionId,
    order: &[(FieldId, RuntimeOrderDirection, RuntimeNullPlacement)],
    values: &[RuntimeValue],
    search: Option<&String>,
    score: Option<f64>,
) -> Result<Vec<u8>, serde_json::Error> {
    match search {
        None => serde_json::to_vec(&(version, schema, collection, order, values)),
        Some(search) => serde_json::to_vec(&(
            version,
            schema,
            collection,
            order,
            values,
            search,
            score.map(f64::to_bits),
        )),
    }
}

fn fnv(bytes: &[u8]) -> String {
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
        .map(|i| u8::from_str_radix(&value[i..i + 2], 16).ok())
        .collect()
}

fn order_signature(
    order: &RuntimeOrder,
) -> Vec<(FieldId, RuntimeOrderDirection, RuntimeNullPlacement)> {
    order
        .terms
        .iter()
        .map(|term| (term.field.id().clone(), term.direction, term.nulls))
        .collect()
}

fn encode_cursor(
    request: &RuntimeReadRequest,
    values: Vec<RuntimeValue>,
    score: Option<f64>,
) -> Result<String, RuntimeQueryError> {
    let signature = order_signature(&request.order);
    let search = request.search.as_ref().map(RuntimeSearchRequest::binding);
    let score = score.filter(|_| request.search.as_ref().is_some_and(|search| search.rank));
    let payload = cursor_payload(
        1,
        &request.schema,
        request.collection.id(),
        &signature,
        &values,
        search.as_ref(),
        score,
    )
    .map_err(|error| RuntimeQueryError::new(RuntimeQueryErrorCode::CursorInvalid).source(error))?;
    let envelope = CursorEnvelope {
        version: 1,
        schema: request.schema.clone(),
        collection: request.collection.id().clone(),
        order: signature,
        values,
        checksum: fnv(&payload),
        search,
        score,
    };
    let bytes = serde_json::to_vec(&envelope).map_err(|error| {
        RuntimeQueryError::new(RuntimeQueryErrorCode::CursorInvalid).source(error)
    })?;
    if bytes.len() > request.limits.max_cursor_bytes {
        // A stored value, not the request, is over the bound: say so with
        // its own code rather than the request's `resource_limit`.
        return Err(RuntimeQueryError::cursor_key_too_large().collection(request.collection.id()));
    }
    Ok(format!("{RUNTIME_CURSOR_PREFIX}{}", hex(&bytes)))
}

fn decode_cursor(
    request: &RuntimeReadRequest,
    backend: DatabaseBackend,
    cursor: &str,
) -> Result<(Vec<RuntimeValue>, Option<f64>), RuntimeQueryError> {
    if cursor.len()
        > request
            .limits
            .max_cursor_bytes
            .checked_mul(2)
            .and_then(|v| v.checked_add(RUNTIME_CURSOR_PREFIX.len()))
            .unwrap_or(usize::MAX)
    {
        return Err(limit_error(request.collection.id()));
    }
    let bytes = cursor
        .strip_prefix(RUNTIME_CURSOR_PREFIX)
        .and_then(unhex)
        .ok_or_else(|| {
            RuntimeQueryError::new(RuntimeQueryErrorCode::CursorInvalid)
                .collection(request.collection.id())
        })?;
    if bytes.len() > request.limits.max_cursor_bytes {
        return Err(limit_error(request.collection.id()));
    }
    let envelope: CursorEnvelope = serde_json::from_slice(&bytes).map_err(|_| {
        RuntimeQueryError::new(RuntimeQueryErrorCode::CursorInvalid)
            .collection(request.collection.id())
    })?;
    let payload = cursor_payload(
        envelope.version,
        &envelope.schema,
        &envelope.collection,
        &envelope.order,
        &envelope.values,
        envelope.search.as_ref(),
        envelope.score,
    )
    .map_err(|_| RuntimeQueryError::new(RuntimeQueryErrorCode::CursorInvalid))?;
    if envelope.version != 1 || envelope.checksum != fnv(&payload) {
        return Err(RuntimeQueryError::new(RuntimeQueryErrorCode::CursorInvalid)
            .collection(request.collection.id()));
    }
    if envelope.schema != request.schema || envelope.collection != *request.collection.id() {
        return Err(
            RuntimeQueryError::new(RuntimeQueryErrorCode::CursorSchemaMismatch)
                .collection(request.collection.id()),
        );
    }
    let signature = order_signature(&request.order);
    // A cursor belongs to exactly one search: no search, or this one.
    let ranks = request.search.as_ref().is_some_and(|search| search.rank);
    if envelope.search != request.search.as_ref().map(RuntimeSearchRequest::binding)
        || envelope.score.is_some() != ranks
        || envelope.score.is_some_and(|score| !score.is_finite())
    {
        return Err(RuntimeQueryError::new(RuntimeQueryErrorCode::CursorInvalid)
            .collection(request.collection.id()));
    }
    if envelope.order != signature
        || envelope.values.len() != signature.len()
        || envelope.values.len() > request.limits.max_cursor_values
    {
        return Err(RuntimeQueryError::new(RuntimeQueryErrorCode::CursorInvalid)
            .collection(request.collection.id()));
    }
    for (value, term) in envelope.values.iter().zip(&request.order.terms) {
        if !is_cursor_value(backend, &term.field, value) {
            return Err(
                RuntimeQueryError::new(RuntimeQueryErrorCode::CursorInvalid).field(&term.field)
            );
        }
    }
    Ok((envelope.values, envelope.score))
}

pub(crate) fn cursor_value_bind(
    backend: DatabaseBackend,
    value: &RuntimeValue,
) -> Option<SqlValue> {
    if backend == DatabaseBackend::Postgres
        && let RuntimeValue::String(text) = value
    {
        return Some(SqlValue::PgKeysetString(text.clone()));
    }
    value_bind(backend, value)
}

/// The cursor values of `record`, as `row` stores them.
///
/// SQLite keeps UUIDs and date-times as text in more than one accepted spelling and
/// booleans as any integer, and compares what is stored. A value in another form is
/// carried in that form: see [`is_cursor_value`].
pub(crate) fn runtime_cursor_values<B: OrmBackend>(
    row: &B::Row,
    order: &RuntimeOrder,
    record: &RuntimeRecord,
) -> Result<Vec<RuntimeValue>, RuntimeRecordError> {
    use crate::graphql::pagination::KeysetValue;
    order
        .terms
        .iter()
        .map(|term| {
            let value = match record.state(&term.field)? {
                super::RuntimeFieldState::Null => return Ok(RuntimeValue::Null),
                super::RuntimeFieldState::Value(value) => value,
                super::RuntimeFieldState::Unloaded => {
                    return Err(RuntimeRecordError::new(
                        super::RuntimeRecordErrorCode::MissingColumn,
                    )
                    .for_field(&term.field));
                }
            };
            let bound = match value {
                RuntimeValue::Uuid(value) => KeysetValue::Uuid(value.to_string()),
                RuntimeValue::DateTime(value) => KeysetValue::String(value.as_str().to_owned()),
                RuntimeValue::Boolean(value) => KeysetValue::Bool(*value),
                value => return Ok(value.clone()),
            };
            let stored = (B::DIALECT == DatabaseBackend::Sqlite)
                .then(|| B::stored_keyset_value(row, term.field.physical_column(), &bound))
                .flatten();
            Ok(match stored {
                Some(KeysetValue::String(text)) => RuntimeValue::String(text),
                Some(KeysetValue::Int(number)) => RuntimeValue::Integer(number),
                _ => value.clone(),
            })
        })
        .collect()
}

/// Whether a cursor may carry `value` for `field`: a value of its kind, `NULL` for a
/// nullable field, or on SQLite another stored form that decodes to its kind.
pub(crate) fn is_cursor_value(
    backend: DatabaseBackend,
    field: &RuntimeFieldHandle,
    value: &RuntimeValue,
) -> bool {
    if value.kind().is_none() {
        return field.nullable();
    }
    if value.kind() == Some(field.value_kind()) {
        return true;
    }
    backend == DatabaseBackend::Sqlite
        && match (field.value_kind(), value) {
            (RuntimeValueKind::Uuid, RuntimeValue::String(text)) => {
                uuid::Uuid::parse_str(text).is_ok()
            }
            (RuntimeValueKind::DateTime, RuntimeValue::String(text)) => {
                super::RuntimeDateTime::parse_stored(text).is_ok()
            }
            (RuntimeValueKind::Boolean, RuntimeValue::Integer(_)) => true,
            _ => false,
        }
}

pub(crate) fn value_bind(backend: DatabaseBackend, value: &RuntimeValue) -> Option<SqlValue> {
    match value {
        RuntimeValue::Null => None,
        RuntimeValue::Boolean(value) => Some(SqlValue::Bool(*value)),
        RuntimeValue::Integer(value) => Some(SqlValue::Int(*value)),
        RuntimeValue::Float(value) => Some(SqlValue::Float(value.get())),
        RuntimeValue::String(value) => Some(SqlValue::String(value.clone())),
        RuntimeValue::Uuid(value) => Some(SqlValue::Uuid(*value)),
        RuntimeValue::Json(value) => Some(SqlValue::Json(value.clone())),
        RuntimeValue::Bytes(value) => Some(SqlValue::Bytes(value.clone())),
        RuntimeValue::DateTime(value) => Some(match backend {
            DatabaseBackend::Postgres => value.native_timestamp_bind(),
            DatabaseBackend::Mssql => SqlValue::temporal_text(value.as_str().to_owned()),
            _ => SqlValue::String(value.as_str().to_owned()),
        }),
        // A scaled `i64` on SQLite and native `NUMERIC` on PostgreSQL.
        RuntimeValue::Decimal(value) => Some(SqlValue::Decimal(*value)),
    }
}

pub(crate) fn placeholder(
    backend: DatabaseBackend,
    index: usize,
    kind: RuntimeValueKind,
) -> String {
    let value = backend.placeholder(index);
    match (backend, kind) {
        (DatabaseBackend::Postgres, RuntimeValueKind::DateTime) => format!("{value}::timestamptz"),
        (DatabaseBackend::Mssql, RuntimeValueKind::DateTime) => {
            format!("CONVERT(datetimeoffset(7), {value}, 127)")
        }
        _ => value,
    }
}

fn runtime_column(
    backend: DatabaseBackend,
    field: &RuntimeFieldHandle,
    row: Option<&str>,
) -> String {
    let column = backend.quote_identifier(field.physical_column());
    match row {
        Some(row) => format!("{row}.{column}"),
        None => column,
    }
}

fn ordered_column(
    backend: DatabaseBackend,
    field: &RuntimeFieldHandle,
    row: Option<&str>,
) -> String {
    let column = runtime_column(backend, field, row);
    if field.value_kind() == RuntimeValueKind::String {
        match backend {
            DatabaseBackend::Postgres => format!("{column} COLLATE \"C\""),
            DatabaseBackend::Sqlite => format!("{column} COLLATE BINARY"),
            _ => column,
        }
    } else {
        column
    }
}

// BIN2 compares case exactly. SQL Server still pads shorter strings with
// spaces during comparison, so distinguish padding ties by Unicode byte length.
pub(super) fn mssql_runtime_text_comparison(
    column: &str,
    bind: &str,
    op: RuntimeScalarOperator,
) -> String {
    use RuntimeScalarOperator as O;
    let left = format!("CONVERT(nvarchar(max), {column}) COLLATE Latin1_General_100_BIN2");
    let right = format!("CONVERT(nvarchar(max), {bind}) COLLATE Latin1_General_100_BIN2");
    let equal = || format!("({left} = {right} AND DATALENGTH({left}) = DATALENGTH({right}))");
    match op {
        O::Eq => equal(),
        O::Ne => format!("NOT {}", equal()),
        O::Lt | O::Lte | O::Gt | O::Gte => {
            let order = if matches!(op, O::Lt | O::Lte) {
                "<"
            } else {
                ">"
            };
            let tie = if matches!(op, O::Lte | O::Gte) {
                "="
            } else {
                ""
            };
            // Compare equal-length prefixes so SQL Server's space padding never
            // inverts characters below U+0020 (such as tab or newline).
            let common_len = format!(
                "(CASE WHEN DATALENGTH({left}) < DATALENGTH({right}) THEN DATALENGTH({left}) ELSE DATALENGTH({right}) END / 2)"
            );
            let left_prefix = format!("LEFT({left}, {common_len})");
            let right_prefix = format!("LEFT({right}, {common_len})");
            format!(
                "({left_prefix} {order} {right_prefix} OR ({left_prefix} = {right_prefix} AND DATALENGTH({left}) {order}{tie} DATALENGTH({right})))"
            )
        }
        O::Contains | O::StartsWith => {
            let comparison = if op == O::Contains { "> 0" } else { "= 1" };
            format!(
                "CASE WHEN {left} IS NULL THEN NULL WHEN DATALENGTH({right}) = 0 THEN 1 ELSE CHARINDEX({right}, {left}) END {comparison}"
            )
        }

        O::EndsWith => {
            let suffix = format!("RIGHT({left}, DATALENGTH({right}) / 2)");
            format!("({suffix} = {right} AND DATALENGTH({suffix}) = DATALENGTH({right}))")
        }
    }
}

fn render_expr(
    backend: DatabaseBackend,
    expr: &PredicateExpr,
    values: &mut Vec<SqlValue>,
) -> String {
    render_scoped(backend, expr, values, None, 0)
}

/// `row` names the current FROM item when it has an alias. At the root of an
/// unaliased read, relation predicates correlate with the source table name.
fn render_scoped(
    backend: DatabaseBackend,
    expr: &PredicateExpr,
    values: &mut Vec<SqlValue>,
    row: Option<&str>,
    level: usize,
) -> String {
    let render_expr =
        |backend: DatabaseBackend, expr: &PredicateExpr, values: &mut Vec<SqlValue>| {
            render_scoped(backend, expr, values, row, level)
        };
    match expr {
        PredicateExpr::Constant(value) => if *value { "1 = 1" } else { "1 = 0" }.to_string(),
        PredicateExpr::IsNull { field, is_null } => format!(
            "{} IS {}NULL",
            runtime_column(backend, field, row),
            if *is_null { "" } else { "NOT " }
        ),
        PredicateExpr::Compare { field, op, value } => {
            let column = ordered_column(backend, field, row);
            let bind = placeholder(backend, values.len() + 1, field.value_kind());
            values.push(value_bind(backend, value).expect("validated non-null literal"));
            if backend == DatabaseBackend::Mssql && field.value_kind() == RuntimeValueKind::String {
                return mssql_runtime_text_comparison(&column, &bind, *op);
            }
            use RuntimeScalarOperator as O;
            match op {
                O::Eq => format!("{column} = {bind}"),
                O::Ne => format!("{column} <> {bind}"),
                O::Lt => format!("{column} < {bind}"),
                O::Lte => format!("{column} <= {bind}"),
                O::Gt => format!("{column} > {bind}"),
                O::Gte => format!("{column} >= {bind}"),
                O::Contains => match backend {
                    DatabaseBackend::Postgres => format!("strpos({column}, {bind}) > 0"),
                    _ => format!("instr({column}, {bind}) > 0"),
                },
                O::StartsWith => match backend {
                    DatabaseBackend::Postgres => {
                        format!("left({column}, char_length({bind})) = {bind}")
                    }
                    _ => format!("instr({column}, {bind}) = 1"),
                },
                O::EndsWith => match backend {
                    DatabaseBackend::Postgres => {
                        format!("right({column}, char_length({bind})) = {bind}")
                    }
                    _ => {
                        let second = placeholder(backend, values.len() + 1, field.value_kind());
                        values
                            .push(value_bind(backend, value).expect("validated non-null literal"));
                        // Starting just after the value yields the empty suffix.
                        // A negative-length start alone instead selects the whole
                        // value when the operand is empty (SQLite treats -0 as 0).
                        format!(
                            "substr({column}, length({column}) - length({bind}) + 1) = {second}"
                        )
                    }
                },
            }
        }
        PredicateExpr::List {
            field,
            op,
            values: operands,
        } => {
            let column = ordered_column(backend, field, row);
            let mut binds = Vec::new();
            for value in operands {
                binds.push(placeholder(backend, values.len() + 1, field.value_kind()));
                values.push(value_bind(backend, value).expect("validated non-null literal"));
            }
            if backend == DatabaseBackend::Mssql && field.value_kind() == RuntimeValueKind::String {
                let comparisons = binds
                    .iter()
                    .map(|bind| {
                        mssql_runtime_text_comparison(&column, bind, RuntimeScalarOperator::Eq)
                    })
                    .collect::<Vec<_>>()
                    .join(" OR ");
                let not = if matches!(op, RuntimeListOperator::NotIn) {
                    "NOT "
                } else {
                    ""
                };
                return format!("{not}({comparisons})");
            }
            format!(
                "{column} {} ({})",
                if matches!(op, RuntimeListOperator::In) {
                    "IN"
                } else {
                    "NOT IN"
                },
                binds.join(", ")
            )
        }
        PredicateExpr::Between { field, low, high } => {
            let column = ordered_column(backend, field, row);
            let low_bind = placeholder(backend, values.len() + 1, field.value_kind());
            values.push(value_bind(backend, low).expect("validated"));
            let high_bind = placeholder(backend, values.len() + 1, field.value_kind());
            values.push(value_bind(backend, high).expect("validated"));
            if backend == DatabaseBackend::Mssql && field.value_kind() == RuntimeValueKind::String {
                let low =
                    mssql_runtime_text_comparison(&column, &low_bind, RuntimeScalarOperator::Gte);
                let high =
                    mssql_runtime_text_comparison(&column, &high_bind, RuntimeScalarOperator::Lte);
                return format!("({low} AND {high})");
            }
            format!("{column} BETWEEN {low_bind} AND {high_bind}")
        }
        PredicateExpr::And(children) => format!(
            "({})",
            children
                .iter()
                .map(|child| render_expr(backend, child, values))
                .collect::<Vec<_>>()
                .join(" AND ")
        ),
        PredicateExpr::Or(children) => format!(
            "({})",
            children
                .iter()
                .map(|child| render_expr(backend, child, values))
                .collect::<Vec<_>>()
                .join(" OR ")
        ),
        PredicateExpr::Not(child) => format!("NOT ({})", render_expr(backend, child, values)),
        PredicateExpr::Relation {
            relation,
            quantifier,
            grant,
            filter,
        } => {
            let outer = row.map_or_else(
                || backend.quote_identifier(relation.source().physical_table()),
                str::to_owned,
            );
            let alias = backend.quote_identifier(&format!("graphql_orm_relation_{level}"));
            let correlation = relation
                .key_pairs()
                .iter()
                .map(|(source, target)| {
                    let target_sql = format!(
                        "{alias}.{}",
                        backend.quote_identifier(target.physical_column())
                    );
                    let source_sql = format!(
                        "{outer}.{}",
                        backend.quote_identifier(source.physical_column())
                    );
                    if backend == DatabaseBackend::Mssql
                        && source.value_kind() == RuntimeValueKind::String
                    {
                        format!(
                            "({target_sql} = {source_sql} AND {})",
                            mssql_runtime_text_comparison(
                                &target_sql,
                                &source_sql,
                                RuntimeScalarOperator::Eq,
                            )
                        )
                    } else {
                        format!("{target_sql} = {source_sql}")
                    }
                })
                .collect::<Vec<_>>()
                .join(" AND ");
            let grant = render_scoped(backend, grant, values, Some(&alias), level + 1);
            let filter = render_scoped(backend, filter, values, Some(&alias), level + 1);
            let (negated, condition) = match quantifier {
                RuntimeRelationQuantifier::Is | RuntimeRelationQuantifier::Some => {
                    (false, format!("({filter})"))
                }
                RuntimeRelationQuantifier::IsNot | RuntimeRelationQuantifier::None => {
                    (true, format!("({filter})"))
                }
                // Unknown counts as not matching, so SQL NULL never satisfies `every`.
                RuntimeRelationQuantifier::Every if backend == DatabaseBackend::Mssql => {
                    (true, format!("CASE WHEN ({filter}) THEN 1 ELSE 0 END = 0"))
                }
                RuntimeRelationQuantifier::Every => (true, format!("NOT (({filter}) IS TRUE)")),
            };
            format!(
                "{}EXISTS (SELECT 1 FROM {} AS {alias} WHERE {correlation} AND ({grant}) AND {condition})",
                if negated { "NOT " } else { "" },
                backend.quote_identifier(relation.target().physical_table()),
            )
        }
    }
}

/// Render the rows after a cursor position in `order`.
///
/// `leads` states that `order` is the read's whole order, so its first column is
/// the first order column. A non-nullable one then also gets a bound of its own,
/// which an index can seek to: see [`super::query::render_keyset_bound_terms`].
pub(crate) fn cursor_after_sql(
    backend: DatabaseBackend,
    order: &[RuntimeEffectiveOrderTerm],
    cursor: &[RuntimeValue],
    values: &mut Vec<SqlValue>,
    row: Option<&str>,
    leads: bool,
) -> String {
    let mut branches = Vec::new();
    // A single strict comparison already is that bound.
    let leading = match (order, cursor) {
        ([first, _, ..], [value, ..])
            if leads && !first.field.nullable() && !matches!(value, RuntimeValue::Null) =>
        {
            let column = ordered_column(backend, &first.field, row);
            let operator = if first.direction == RuntimeOrderDirection::Asc {
                ">="
            } else {
                "<="
            };
            let bind = placeholder(backend, values.len() + 1, first.field.value_kind());
            values.push(cursor_value_bind(backend, value).expect("validated cursor"));
            Some(format!("{column} {operator} {bind}"))
        }
        _ => None,
    };
    for index in 0..order.len() {
        let mut terms = Vec::new();
        for prior in 0..index {
            terms.push(cursor_equal(
                backend,
                &order[prior],
                &cursor[prior],
                values,
                row,
            ));
        }
        terms.push(cursor_compare(
            backend,
            &order[index],
            &cursor[index],
            values,
            row,
            leads && index == 0,
        ));
        branches.push(format!("({})", terms.join(" AND ")));
    }
    let position = format!("({})", branches.join(" OR "));
    match leading {
        Some(bound) => format!("({bound} AND {position})"),
        None => position,
    }
}

/// The predicate for rows that a bounded read running to the end of `order` has
/// not reached: its first column is not nullable, holds `NULL`, and natively
/// sorts last. `None` when the read reaches such rows itself.
pub(crate) fn unreached_null_predicate(
    backend: DatabaseBackend,
    order: &[RuntimeEffectiveOrderTerm],
    row: Option<&str>,
) -> Option<String> {
    let first = order.first()?;
    // Without the collation of the order, which `IS NULL` does not depend on:
    // PostgreSQL 17 drops the test for a `NOT NULL` column only when it names the
    // column alone.
    (!first.field.nullable() && nulls_natively_last(backend, first))
        .then(|| format!("{} IS NULL", runtime_column(backend, &first.field, row)))
}

fn nulls_natively_last(backend: DatabaseBackend, term: &RuntimeEffectiveOrderTerm) -> bool {
    super::query::native_nulls_last(backend, term.direction == RuntimeOrderDirection::Asc)
}

pub(crate) fn effective_terms(
    order: &RuntimeOrder,
    backward: bool,
) -> Vec<RuntimeEffectiveOrderTerm> {
    if !backward {
        return order.terms.clone();
    }
    order
        .terms
        .iter()
        .map(|term| RuntimeEffectiveOrderTerm {
            field: term.field.clone(),
            direction: if term.direction == RuntimeOrderDirection::Asc {
                RuntimeOrderDirection::Desc
            } else {
                RuntimeOrderDirection::Asc
            },
            nulls: match term.nulls {
                RuntimeNullPlacement::First => RuntimeNullPlacement::Last,
                RuntimeNullPlacement::Last => RuntimeNullPlacement::First,
            },
        })
        .collect()
}

pub(crate) fn render_order_terms(
    backend: DatabaseBackend,
    terms: &[RuntimeEffectiveOrderTerm],
    row: Option<&str>,
) -> String {
    terms
        .iter()
        .flat_map(|term| {
            let column = ordered_column(backend, &term.field, row);
            let direction = if term.direction == RuntimeOrderDirection::Asc {
                "ASC"
            } else {
                "DESC"
            };
            // A NOT NULL column needs no null rank, and an index on the order
            // columns can supply the order only without one.
            let null_rank = term.field.nullable().then(|| {
                let null_rank = u8::from(term.nulls == RuntimeNullPlacement::Last);
                format!(
                    "CASE WHEN {column} IS NULL THEN {null_rank} ELSE {} END ASC",
                    1 - null_rank
                )
            });
            null_rank
                .into_iter()
                .chain([format!("{column} {direction}")])
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn cursor_equal(
    backend: DatabaseBackend,
    term: &RuntimeEffectiveOrderTerm,
    value: &RuntimeValue,
    values: &mut Vec<SqlValue>,
    row: Option<&str>,
) -> String {
    let column = ordered_column(backend, &term.field, row);
    if matches!(value, RuntimeValue::Null) {
        format!("{column} IS NULL")
    } else {
        let bind = placeholder(backend, values.len() + 1, term.field.value_kind());
        values.push(cursor_value_bind(backend, value).expect("validated cursor"));
        format!("{column} = {bind}")
    }
}

fn cursor_compare(
    backend: DatabaseBackend,
    term: &RuntimeEffectiveOrderTerm,
    value: &RuntimeValue,
    values: &mut Vec<SqlValue>,
    row: Option<&str>,
    leading: bool,
) -> String {
    let column = ordered_column(backend, &term.field, row);
    match value {
        RuntimeValue::Null => match term.nulls {
            RuntimeNullPlacement::First => format!("{column} IS NOT NULL"),
            RuntimeNullPlacement::Last => "1 = 0".to_string(),
        },
        value => {
            let bind = placeholder(backend, values.len() + 1, term.field.value_kind());
            values.push(cursor_value_bind(backend, value).expect("validated cursor"));
            let operator = if term.direction == RuntimeOrderDirection::Asc {
                ">"
            } else {
                "<"
            };
            let scalar = format!("{column} {operator} {bind}");
            if !term.field.nullable() {
                // A live column can accept NULL against its declaration. Name it
                // where it sorts last, except in the bound an index seeks to:
                // `unreached_null_predicate` covers that one.
                return if !leading && nulls_natively_last(backend, term) {
                    format!("({column} IS NULL OR {scalar})")
                } else {
                    scalar
                };
            }
            match term.nulls {
                RuntimeNullPlacement::First => format!("({column} IS NOT NULL AND {scalar})"),
                RuntimeNullPlacement::Last => format!("({column} IS NULL OR {scalar})"),
            }
        }
    }
}

const SEARCH_ALIAS: &str = "__gom_search";
const SEARCH_ROW: &str = "__gom_search_row";

/// `JOIN (matching documents) AS __gom_search ON <key>` and its binds, for a
/// read's table. The documents expose only their key and score, so no column
/// of the collection is shadowed.
fn render_search_join(
    backend: DatabaseBackend,
    table: &str,
    search: &RuntimeSearchRequest,
    values: &mut Vec<SqlValue>,
) -> String {
    let key = &search.helper_key;
    let score = &search.helper_score;
    let query = search.query_text();
    let input = crate::graphql::filters::SearchInput {
        query,
        mode: search.input.mode,
        min_score: None,
    };
    let documents = match backend {
        DatabaseBackend::Postgres => {
            let docs = super::search::search_table_name(table);
            let mode = input.mode.unwrap_or_default();
            let text = if mode == crate::graphql::filters::SearchMode::Prefix {
                super::search::postgres_prefix_query(&input, search.min_token_len)
            } else {
                input.query.clone()
            };
            let lang_bind = placeholder(backend, values.len() + 1, RuntimeValueKind::String);
            values.push(SqlValue::String(search.language.clone()));
            let bind = placeholder(backend, values.len() + 1, RuntimeValueKind::String);
            values.push(SqlValue::String(text));
            format!(
                "SELECT entity_pk AS {key}, CAST(ts_rank_cd(document_vector, __gom_q) AS DOUBLE PRECISION) AS {score} \
                 FROM {docs}, {}(CAST({lang_bind} AS text)::regconfig, {bind}) AS __gom_q WHERE document_vector @@ __gom_q",
                super::search::postgres_tsquery_function(mode),
            )
        }
        _ => {
            let fts = super::search::sqlite_fts_table_name(table);
            let bind = placeholder(backend, values.len() + 1, RuntimeValueKind::String);
            values.push(SqlValue::String(super::search::sqlite_fts_query(
                &input,
                search.min_token_len,
            )));
            format!(
                "SELECT entity_pk AS {key}, {} AS {score} \
                 FROM {fts} WHERE {fts} MATCH {bind}",
                sqlite_isolated_score(&fts),
            )
        }
    };
    format!(
        " JOIN ({documents}) AS {SEARCH_ALIAS} ON CAST({SEARCH_ROW}.{} AS TEXT) = {SEARCH_ALIAS}.{key}",
        backend.quote_identifier(&search.key_column),
    )
}

/// The SQLite relevance of one matched document, computed from that document
/// alone: the weighted count of matched phrase instances in each weight column.
///
/// `highlight(fts, column, marker, '')` returns the column text with one
/// one-character marker before every matched phrase instance (overlapping
/// instances share one), so its length minus the column's length is that
/// column's match count. Unlike `bm25`, it reads no corpus statistics (row
/// count, average length or document frequency), so neither a visible row's
/// score nor the order of visible rows depends on rows the caller cannot see.
/// The weights are A 1.0, B 0.7, C 0.4 and D 0.1; FTS5 columns 1 to 4 are
/// `weight_a` to `weight_d`.
fn sqlite_isolated_score(fts: &str) -> String {
    let terms = [
        (1, "weight_a", "1.0"),
        (2, "weight_b", "0.7"),
        (3, "weight_c", "0.4"),
        (4, "weight_d", "0.1"),
    ]
    .iter()
    .map(|(index, column, weight)| {
        format!(
            "{weight} * COALESCE(LENGTH(highlight({fts}, {index}, char(1), '')) - LENGTH({column}), 0)"
        )
    })
    .collect::<Vec<_>>();
    format!("({})", terms.join(" + "))
}

fn render_min_score(
    backend: DatabaseBackend,
    search: &RuntimeSearchRequest,
    values: &mut Vec<SqlValue>,
) -> Option<String> {
    let min_score = search.input.min_score?;
    let bind = placeholder(backend, values.len() + 1, RuntimeValueKind::Float);
    values.push(SqlValue::Float(min_score));
    Some(format!("{SEARCH_ALIAS}.{} >= {bind}", search.helper_score))
}

#[expect(
    clippy::type_complexity,
    reason = "return the read SQL and binds alongside optional count SQL and its binds"
)]
fn render_request(
    request: &RuntimeReadRequest,
    backend: DatabaseBackend,
) -> Result<(String, Vec<SqlValue>, Option<(String, Vec<SqlValue>)>, bool), RuntimeQueryError> {
    if !matches!(backend, DatabaseBackend::Sqlite | DatabaseBackend::Postgres) {
        return Err(
            RuntimeQueryError::new(RuntimeQueryErrorCode::UnsupportedBackend)
                .collection(request.collection.id()),
        );
    }
    let mut values = Vec::new();
    let mut predicates = Vec::new();
    let table = request.collection.physical_table();
    let row = request.search.as_ref().map(|_| SEARCH_ROW);
    let source = backend.quote_identifier(table);
    let source = if let Some(row) = row {
        format!("{source} AS {row}")
    } else {
        source
    };
    // The join precedes the WHERE clause, so its binds come first.
    let join = request
        .search
        .as_ref()
        .map(|search| render_search_join(backend, table, search, &mut values))
        .unwrap_or_default();
    if let Some(predicate) = &request.predicate {
        predicates.push(render_scoped(backend, &predicate.expr, &mut values, row, 0));
    }
    if let Some(min_score) = request
        .search
        .as_ref()
        .and_then(|search| render_min_score(backend, search, &mut values))
    {
        predicates.push(min_score);
    }
    let (size, cursor, backward) = match &request.page {
        RuntimePageRequest::First { size, after } => (*size, after, false),
        RuntimePageRequest::Last { size, before } => (*size, before, true),
    };
    let effective = effective_terms(&request.order, backward);
    if let Some(cursor) = cursor {
        let (cursor_values, cursor_score) = decode_cursor(request, backend, cursor)?;
        let filter_binds = request
            .predicate
            .as_ref()
            .map_or(0, |predicate| predicate.binds);
        if filter_binds
            .checked_add(cursor_values.len())
            .is_none_or(|total| total > request.limits.max_bind_parameters)
        {
            return Err(limit_error(request.collection.id()));
        }
        predicates.push(match (request.search.as_ref(), cursor_score) {
            // Relevance leads the keyset: a strictly lower score (higher when
            // paging backwards), or the same score and the remaining order.
            // Binds follow their placeholders' order in the SQL text.
            (Some(search), Some(score)) if search.rank => {
                let score_column = format!("{SEARCH_ALIAS}.{}", search.helper_score);
                let first = placeholder(backend, values.len() + 1, RuntimeValueKind::Float);
                values.push(SqlValue::Float(score));
                let second = placeholder(backend, values.len() + 1, RuntimeValueKind::Float);
                values.push(SqlValue::Float(score));
                let after =
                    cursor_after_sql(backend, &effective, &cursor_values, &mut values, row, false);
                let operator = if backward { ">" } else { "<" };
                format!(
                    "({score_column} {operator} {first} OR ({score_column} = {second} AND {after}))"
                )
            }
            _ => cursor_after_sql(backend, &effective, &cursor_values, &mut values, row, true),
        });
    }
    if values.len() > request.limits.max_bind_parameters {
        return Err(limit_error(request.collection.id()));
    }
    let columns = request
        .decode_projection
        .fields()
        .iter()
        .map(|field| {
            let column = backend.quote_identifier(field.physical_column());
            match row {
                Some(row) => format!("{row}.{column} AS {column}"),
                None => column,
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let score_column = request.search.as_ref().map_or_else(String::new, |search| {
        let score = &search.helper_score;
        format!(", {SEARCH_ALIAS}.{score} AS {score}")
    });
    let mut sql = format!("SELECT {columns}{score_column} FROM {source}{join}");
    if !predicates.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&predicates.join(" AND "));
    }
    let order_sql = render_order_terms(backend, &effective, row);
    sql.push_str(" ORDER BY ");
    if let Some(search) = request.search.as_ref().filter(|search| search.rank) {
        sql.push_str(&format!(
            "{SEARCH_ALIAS}.{} {}, ",
            search.helper_score,
            if backward { "ASC" } else { "DESC" }
        ));
    }
    sql.push_str(&order_sql);
    sql.push_str(&format!(" LIMIT {}", size + 1));
    let count = if request.include_total_count {
        let (matching, count_values) = render_matching_rows(request, backend);
        if count_values.len() > request.limits.max_bind_parameters {
            return Err(limit_error(request.collection.id()));
        }
        let alias = backend.quote_identifier("__graphql_orm_runtime_count");
        Some((
            format!("SELECT COUNT(*) AS {alias}{matching}"),
            count_values,
        ))
    } else {
        None
    };
    Ok((sql, values, count, backward))
}

/// ` FROM .. WHERE ..` for every row the request matches, without its cursor.
fn render_matching_rows(
    request: &RuntimeReadRequest,
    backend: DatabaseBackend,
) -> (String, Vec<SqlValue>) {
    let mut values = Vec::new();
    let table = request.collection.physical_table();
    let row = request.search.as_ref().map(|_| SEARCH_ROW);
    let mut sql = format!(" FROM {}", backend.quote_identifier(table));
    if let Some(search) = &request.search {
        let join = render_search_join(backend, table, search, &mut values);
        sql.push_str(&format!(" AS {SEARCH_ROW}{join}"));
    }
    let mut predicates = Vec::new();
    if let Some(predicate) = &request.predicate {
        predicates.push(render_scoped(backend, &predicate.expr, &mut values, row, 0));
    }
    if let Some(min_score) = request
        .search
        .as_ref()
        .and_then(|search| render_min_score(backend, search, &mut values))
    {
        predicates.push(min_score);
    }
    if !predicates.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&predicates.join(" AND "));
    }
    (sql, values)
}

/// The statement that finds a matching row this bounded read passed over when it
/// ran to the end of its order, or `None` when there can be none. See
/// [`unreached_null_predicate`].
fn render_unreached_null(
    request: &RuntimeReadRequest,
    backend: DatabaseBackend,
) -> Option<(String, Vec<SqlValue>)> {
    let backward = match &request.page {
        RuntimePageRequest::First { after, .. } => after.as_ref().map(|_| false),
        RuntimePageRequest::Last { before, .. } => before.as_ref().map(|_| true),
    }?;
    // Relevance leads a ranked search, whose bound names such rows inline.
    if request.search.as_ref().is_some_and(|search| search.rank) {
        return None;
    }
    let row = request.search.as_ref().map(|_| SEARCH_ROW);
    let order = effective_terms(&request.order, backward);
    let predicate = unreached_null_predicate(backend, &order, row)?;
    let (mut sql, values) = render_matching_rows(request, backend);
    let filtered = request.predicate.is_some()
        || request
            .search
            .as_ref()
            .is_some_and(|search| search.input.min_score.is_some());
    sql.push_str(if filtered { " AND " } else { " WHERE " });
    sql.push_str(&predicate);
    Some((format!("SELECT 1 AS unreached{sql} LIMIT 1"), values))
}

impl<B> crate::db::Database<B>
where
    B: OrmBackend + RuntimeRowDecoder,
{
    /// Execute a validated bounded runtime keyset read.
    ///
    /// `auth` is applied through the existing backend auth-context path. Hosts
    /// remain responsible for structurally composing required authorization
    /// predicates before constructing the request.
    ///
    /// # Errors
    ///
    /// Returns stable validation/cursor/capability/decode/execution errors. No
    /// safe error display contains SQL, identifiers, cursor values, or row data.
    pub async fn execute_runtime_read(
        &self,
        request: &RuntimeReadRequest,
        auth: Option<&DbAuthContext>,
    ) -> Result<RuntimeConnection, RuntimeQueryError> {
        self.execute_runtime_read_guarded(request, auth, None)
            .await?
            .ok_or_else(|| {
                RuntimeQueryError::new(RuntimeQueryErrorCode::BackendExecution)
                    .collection(request.collection.id())
            })
    }

    /// [`Self::execute_runtime_read`] with an optional guard statement run last
    /// in the read's own transaction. `None` means the guard returned a row, or
    /// the guarded transaction could not complete; the read's rows are then
    /// discarded unread.
    pub(crate) async fn execute_runtime_read_guarded(
        &self,
        request: &RuntimeReadRequest,
        auth: Option<&DbAuthContext>,
        guard: Option<&RuntimeReadGuard>,
    ) -> Result<Option<RuntimeConnection>, RuntimeQueryError> {
        if !B::RUNTIME_ROW_DECODING_SUPPORTED {
            return Err(
                RuntimeQueryError::new(RuntimeQueryErrorCode::UnsupportedBackend)
                    .collection(request.collection.id()),
            );
        }
        let (sql, values, count, backward) = render_request(request, B::DIALECT)?;
        let (rows, count_rows) = if let Some(guard) = guard {
            let mut statements: Vec<(&str, &[SqlValue])> = vec![(&sql, &values)];
            if let Some((count_sql, count_values)) = &count {
                statements.push((count_sql, count_values));
            }
            let Some((rows, count_rows)) = guarded_rows::<B>(self.pool(), guard, &statements, auth)
                .await
                .map_err(|error| {
                    RuntimeQueryError::new(RuntimeQueryErrorCode::BackendExecution)
                        .collection(request.collection.id())
                        .source(error)
                })?
            else {
                return Ok(None);
            };
            (rows, count_rows)
        } else if let Some((count_sql, count_values)) = count {
            let (rows, count_rows) = super::fetch_rows_pair_with_auth::<B>(
                self.pool(),
                &sql,
                &values,
                &count_sql,
                &count_values,
                auth,
            )
            .await
            .map_err(|error| {
                RuntimeQueryError::new(RuntimeQueryErrorCode::BackendExecution)
                    .collection(request.collection.id())
                    .source(error)
            })?;
            (rows, Some(count_rows))
        } else {
            let rows = super::fetch_rows_with_auth::<B>(self.pool(), &sql, &values, auth)
                .await
                .map_err(|error| {
                    RuntimeQueryError::new(RuntimeQueryErrorCode::BackendExecution)
                        .collection(request.collection.id())
                        .source(error)
                })?;
            (rows, None)
        };
        let requested = match request.page {
            RuntimePageRequest::First { size, .. } | RuntimePageRequest::Last { size, .. } => {
                usize::try_from(size).map_err(|_| {
                    RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidRequest)
                        .collection(request.collection.id())
                })?
            }
        };
        let lookahead = rows.len() > requested;
        if !lookahead && let Some((sql, values)) = render_unreached_null(request, B::DIALECT) {
            let backend_error = |error| {
                RuntimeQueryError::new(RuntimeQueryErrorCode::BackendExecution)
                    .collection(request.collection.id())
                    .source(error)
            };
            let unreached = if let Some(guard) = guard {
                let Some((unreached, _)) =
                    guarded_rows::<B>(self.pool(), guard, &[(&sql, &values)], auth)
                        .await
                        .map_err(backend_error)?
                else {
                    return Ok(None);
                };
                unreached
            } else {
                super::fetch_rows_with_auth::<B>(self.pool(), &sql, &values, auth)
                    .await
                    .map_err(backend_error)?
            };
            if !unreached.is_empty() {
                return Err(RuntimeQueryError::new(RuntimeQueryErrorCode::Decode)
                    .field(&request.order.terms[0].field)
                    .source(super::query::null_in_not_null_column()));
            }
        }
        let mut decoded = rows
            .into_iter()
            .take(requested)
            .map(|row| {
                let score = request
                    .search
                    .as_ref()
                    .map(|search| B::try_get_f64(&row, &search.helper_score))
                    .transpose()
                    .map_err(|error| {
                        RuntimeQueryError::new(RuntimeQueryErrorCode::Decode).source(error)
                    })?;
                let record = request
                    .decode_projection
                    .decode_row::<B>(&row)
                    .map_err(RuntimeQueryError::from)?;
                let cursor_values = runtime_cursor_values::<B>(&row, &request.order, &record)
                    .map_err(RuntimeQueryError::from)?;
                Ok::<_, RuntimeQueryError>((record, cursor_values, score))
            })
            .collect::<Result<Vec<_>, _>>()?;
        if backward {
            decoded.reverse();
        }
        let mut edges = Vec::with_capacity(decoded.len());
        for (decoded_record, cursor_values, score) in decoded {
            let cursor = encode_cursor(request, cursor_values, score)?;
            let node = decoded_record
                .into_projection(&request.output_projection)
                .map_err(RuntimeQueryError::from)?;
            edges.push(RuntimeEdge {
                node,
                cursor,
                score: score.map(RuntimeScore),
            });
        }
        let start_cursor = edges.first().map(|edge| edge.cursor.clone());
        let end_cursor = edges.last().map(|edge| edge.cursor.clone());
        let cursor_present = match &request.page {
            RuntimePageRequest::First { after, .. } => after.is_some(),
            RuntimePageRequest::Last { before, .. } => before.is_some(),
        };
        let page_info = if backward {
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
        };
        let total_count = match count_rows {
            None => None,
            Some(rows) if rows.len() == 1 => Some(
                B::try_get_i64(&rows[0], "__graphql_orm_runtime_count").map_err(|error| {
                    RuntimeQueryError::new(RuntimeQueryErrorCode::Decode)
                        .collection(request.collection.id())
                        .source(error)
                })?,
            ),
            Some(_) => {
                return Err(RuntimeQueryError::new(RuntimeQueryErrorCode::Decode)
                    .collection(request.collection.id()));
            }
        };
        Ok(Some(RuntimeConnection {
            edges,
            page_info,
            total_count,
        }))
    }
}

/// The admission a guarded read runs in its own transaction, before its read
/// statements: `prelude` (locks on the tables the read touches, so their state
/// cannot change until the transaction ends), then `sql`. Any row from `sql`
/// refuses the read, which then never runs.
#[derive(Clone, Debug)]
pub(crate) struct RuntimeReadGuard {
    pub(crate) prelude: Vec<String>,
    pub(crate) sql: String,
    pub(crate) values: Vec<SqlValue>,
}

/// Run `reads` (one or two statements) after `guard` in one transaction.
///
/// `Ok(Some(..))` holds the first read's rows and, when present, the second's.
/// `Ok(None)` means the read is refused: the admission returned a row, or the
/// prelude or admission failed (for example on a lock timeout); the reads did
/// not run. A failed read is the error.
pub(crate) async fn guarded_rows<B: OrmBackend>(
    pool: &B::Pool,
    guard: &RuntimeReadGuard,
    reads: &[(&str, &[SqlValue])],
    auth: Option<&DbAuthContext>,
) -> crate::Result<Option<(Vec<B::Row>, Option<Vec<B::Row>>)>> {
    Ok(guarded_row_sets::<B>(pool, guard, reads, auth)
        .await?
        .and_then(|sets| {
            let mut results = sets.into_iter();
            results.next().map(|rows| (rows, results.next()))
        }))
}

/// [`guarded_rows`] for any number of reads: one row set per read, in order.
pub(crate) async fn guarded_row_sets<B: OrmBackend>(
    pool: &B::Pool,
    guard: &RuntimeReadGuard,
    reads: &[(&str, &[SqlValue])],
    auth: Option<&DbAuthContext>,
) -> crate::Result<Option<Vec<Vec<B::Row>>>> {
    let prelude = guard.prelude.iter().map(String::as_str).collect::<Vec<_>>();
    match super::fetch_rows_admitted_with_auth::<B>(
        pool,
        &prelude,
        (&guard.sql, &guard.values),
        reads,
        auth,
    )
    .await
    {
        Err(_) | Ok(None) => Ok(None),
        Ok(Some(read)) => Ok(Some(read?)),
    }
}

#[cfg(feature = "runtime-graphql")]
impl ValidatedRuntimeSchema {
    // Identity is not public Filter permission. Only a checked complete RuntimeKey
    // may enter this private path, after the runtime host's read authorization.
    pub(crate) fn runtime_identity_predicate(
        &self,
        key: &super::RuntimeKey,
    ) -> Result<RuntimePredicate, RuntimeQueryError> {
        if self.fingerprint() != key.schema().fingerprint() || key.validate().is_err() {
            return Err(RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidHandle));
        }
        let current = self
            .resolve_collection(key.collection().id())
            .map_err(|_| RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidHandle))?;
        if &current != key.collection()
            || key.fields().iter().any(|(field, _)| {
                self.resolve_field(&current, field.id()).as_ref().ok() != Some(field)
            })
        {
            return Err(RuntimeQueryError::new(RuntimeQueryErrorCode::InvalidHandle));
        }
        Ok(RuntimePredicate {
            schema: self.fingerprint(),
            collection: key.collection().id().clone(),
            expr: PredicateExpr::And(
                key.fields()
                    .iter()
                    .map(|(field, value)| PredicateExpr::Compare {
                        field: field.clone(),
                        op: RuntimeScalarOperator::Eq,
                        value: value.clone(),
                    })
                    .collect(),
            ),
            nodes: key.fields().len() + 1,
            depth: 2,
            binds: key.fields().len(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphql::orm::{
        RuntimeCollection, RuntimeDateTime, RuntimeField, RuntimeOrderTerm, RuntimeSchema,
    };

    #[test]
    fn runtime_datetime_binds_preserve_stored_values() {
        for stored in [
            "0001-01-01T00:00:00.000000Z",
            "+10000-01-01T00:00:00.000000Z",
            "0000-12-31T23:00:00.000000Z",
            "-0001-06-01T00:00:00.000000Z",
            "2016-12-31T23:59:60.125000Z",
        ] {
            let value = RuntimeValue::DateTime(RuntimeDateTime::parse_stored(stored).unwrap());
            let bind = |backend| value_bind(backend, &value);
            assert!(
                matches!(bind(DatabaseBackend::Postgres), Some(SqlValue::Temporal(t)) if t.as_text() == stored)
            );
            assert!(
                matches!(bind(DatabaseBackend::Mssql), Some(SqlValue::Temporal(t)) if t.as_text() == stored)
            );
            assert!(
                matches!(bind(DatabaseBackend::Sqlite), Some(SqlValue::String(t)) if t == stored)
            );
        }
    }

    /// Unranked search cursors keep their earlier digest, so they stay valid
    /// across the scoring change; relevance-ordered ones name the scoring
    /// function, so a cursor carrying an earlier score is refused.
    #[test]
    fn search_cursor_digests_name_the_scoring_function_only_when_ranked() {
        let request = |rank: bool| RuntimeSearchRequest {
            schema: serde_json::from_str("\"0123456789abcdef\"").unwrap(),
            collection: collection_id("records"),
            input: crate::graphql::filters::SearchInput {
                query: "bridge".into(),
                mode: None,
                min_score: Some(0.5),
            },
            language: "english".into(),
            remove_diacritics: false,
            min_token_len: 2,
            key_column: "id".into(),
            helper_key: "__gom_search_key".into(),
            helper_score: "__gom_search_score".into(),
            rank,
        };
        let legacy = |rank: bool| {
            fnv(serde_json::to_string(&(
                "bridge",
                "Plain".to_string(),
                Some(0.5_f64.to_bits()),
                rank,
            ))
            .unwrap()
            .as_bytes())
        };
        assert_eq!(request(false).binding(), legacy(false));
        assert_ne!(request(true).binding(), legacy(true));
        assert_ne!(request(true).binding(), request(false).binding());
    }

    fn collection_id(value: &str) -> CollectionId {
        CollectionId::new(value).unwrap()
    }

    fn field_id(value: &str) -> FieldId {
        FieldId::new(value).unwrap()
    }

    fn field(id: &str, kind: RuntimeValueKind, nullable: bool) -> RuntimeField {
        RuntimeField {
            description: None,
            classification: None,
            export: None,
            id: field_id(id),
            api_name: id.to_string(),
            physical_column: id.to_string(),
            value_kind: kind,
            nullable,
            unique: id == "id",
            filterable: true,
            sortable: kind != RuntimeValueKind::Json,
            generated: false,
            default: None,
            format: None,
            auto_timestamp: None,
            auto_actor: None,
        }
    }

    fn schema() -> ValidatedRuntimeSchema {
        schema_with(Vec::new())
    }

    fn schema_with(more: Vec<RuntimeField>) -> ValidatedRuntimeSchema {
        let id = field("id", RuntimeValueKind::Integer, false);
        let mut fields = vec![
            id.clone(),
            field("name", RuntimeValueKind::String, false),
            field("note", RuntimeValueKind::String, true),
            field("data", RuntimeValueKind::Json, true),
        ];
        fields.extend(more);
        RuntimeSchema {
            repository_only: false,
            format_version: 1,
            collections: vec![RuntimeCollection {
                node_identity: None,
                live_subscriptions: None,
                description: None,
                classification: None,
                id: collection_id("items"),
                api_type_name: "Item".to_string(),
                api_plural_name: "Items".to_string(),
                physical_table: "runtime_items".to_string(),
                primary_key: vec![id.id.clone()],
                append_only: false,
                retention_purge: false,
                fields,
                relations: vec![],
                indexes: vec![],
                composite_unique: vec![],
                default_order: vec![RuntimeOrderTerm {
                    field: id.id,
                    direction: RuntimeOrderDirection::Asc,
                }],
                label_fields: Vec::new(),
                search: None,
            }],
        }
        .validate()
        .unwrap()
    }

    /// Values that JSON returns exactly keep the form that every version reads.
    #[test]
    fn cursors_return_every_value_exactly() {
        #[derive(serde::Serialize, serde::Deserialize)]
        struct Cursor {
            #[serde(with = "cursor_values")]
            values: Vec<RuntimeValue>,
            #[serde(with = "cursor_score")]
            score: Option<f64>,
        }
        let float =
            |value| RuntimeValue::Float(crate::graphql::orm::RuntimeFloat::new(value).unwrap());
        let decimal = r#"{"decimal":{"value":"12.50","definition":{"precision":12,"scale":2}}}"#;
        let unchanged = vec![
            RuntimeValue::Null,
            RuntimeValue::Boolean(true),
            RuntimeValue::Integer(i64::MIN),
            float(-0.5),
            float(100.07),
            float(f64::MAX),
            RuntimeValue::String("é".into()),
            RuntimeValue::Uuid(uuid::Uuid::from_u128(10)),
            RuntimeValue::Json(serde_json::json!({"float": "1"})),
            RuntimeValue::Bytes(vec![0, 255]),
            RuntimeValue::DateTime(RuntimeDateTime::parse_stored("2024-01-01T00:00:00Z").unwrap()),
            serde_json::from_str(decimal).unwrap(),
        ];
        let before = serde_json::to_string(&unchanged).unwrap();
        let cursor = Cursor {
            values: unchanged.clone(),
            score: Some(0.25),
        };
        let json = serde_json::to_string(&cursor).unwrap();
        assert_eq!(json, format!(r#"{{"values":{before},"score":0.25}}"#));
        let read: Cursor = serde_json::from_str(&json).unwrap();
        assert_eq!((read.values, read.score), (unchanged, Some(0.25)));

        let mut as_text = 0;
        for step in 0..5_000 {
            let value = f64::from(step) * 0.000_123;
            let cursor = Cursor {
                values: vec![float(value)],
                score: Some(value),
            };
            let json = serde_json::to_string(&cursor).unwrap();
            as_text += usize::from(json.contains(r#"{"float":""#));
            let read: Cursor = serde_json::from_str(&json).unwrap();
            assert_eq!((read.values, read.score), (cursor.values, Some(value)));
        }
        assert!(as_text > 0);
        for forged in ["NaN", "inf", "x"] {
            let json = format!(r#"{{"values":[{{"float":"{forged}"}}],"score":null}}"#);
            assert!(serde_json::from_str::<Cursor>(&json).is_err());
        }
    }

    /// A cursor can be forged: what is not a stored form of the field is refused, so
    /// it cannot compare a column with a value of another kind.
    #[test]
    fn cursor_values_are_of_the_kind_of_their_field() {
        use RuntimeValueKind::{Boolean, DateTime, Uuid};
        let schema = schema_with(vec![
            field("token", Uuid, false),
            field("at", DateTime, true),
            field("flag", Boolean, false),
        ]);
        let items = schema.resolve_collection(&collection_id("items")).unwrap();
        let text = |value: &str| RuntimeValue::String(value.to_string());
        for (name, value, sqlite, elsewhere) in [
            (
                "token",
                text("0AABCDEF00004000800000000000ABCD"),
                true,
                false,
            ),
            ("token", text("not a UUID"), false, false),
            ("token", RuntimeValue::Null, false, false),
            ("at", text("2024-01-01T00:00:00Z"), true, false),
            ("at", text("zzzz"), false, false),
            ("at", RuntimeValue::Integer(1), false, false),
            ("at", RuntimeValue::Null, true, true),
            ("flag", RuntimeValue::Integer(-1), true, false),
            ("flag", text("1"), false, false),
            ("flag", RuntimeValue::Boolean(true), true, true),
            ("name", text("any"), true, true),
            ("name", RuntimeValue::Integer(1), false, false),
        ] {
            let field = schema.resolve_field(&items, &field_id(name)).unwrap();
            for (backend, accepted) in [
                (DatabaseBackend::Sqlite, sqlite),
                (DatabaseBackend::Postgres, elsewhere),
            ] {
                assert_eq!(
                    is_cursor_value(backend, &field, &value),
                    accepted,
                    "{name}, {value:?}, {backend:?}"
                );
            }
        }
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    #[test]
    fn mutation_counts_emitted_backend_slots_including_nested_native_reuse() {
        let schema = schema();
        let collection = schema.resolve_collection(&collection_id("items")).unwrap();
        let name = schema
            .resolve_field(&collection, &field_id("name"))
            .unwrap();
        for literal in ["", "π%_\\"] {
            let compare = |op| {
                schema
                    .runtime_compare(
                        &collection,
                        &name,
                        op,
                        RuntimeValue::String(literal.into()),
                        RuntimeQueryLimits::default(),
                    )
                    .unwrap()
            };
            let suffix = compare(RuntimeScalarOperator::EndsWith);
            let prefix = compare(RuntimeScalarOperator::StartsWith);
            let nested = schema
                .runtime_and(
                    &collection,
                    vec![
                        suffix.clone(),
                        schema
                            .runtime_or(
                                &collection,
                                vec![
                                    schema
                                        .runtime_not(
                                            &collection,
                                            prefix.clone(),
                                            Default::default(),
                                        )
                                        .unwrap(),
                                    suffix.clone(),
                                ],
                                Default::default(),
                            )
                            .unwrap(),
                    ],
                    Default::default(),
                )
                .unwrap();
            for backend in [DatabaseBackend::Sqlite, DatabaseBackend::Postgres] {
                let suffix_slots = if backend == DatabaseBackend::Sqlite {
                    2
                } else {
                    1
                };
                assert_eq!(suffix.mutation_bind_count(backend), suffix_slots);
                assert_eq!(prefix.mutation_bind_count(backend), 1);
                assert_eq!(nested.mutation_bind_count(backend), 2 * suffix_slots + 1);
                // Existing surrounding query values change numbering, not slot cost.
                let mut values = vec![SqlValue::Int(0)];
                let sql = nested.render(backend, &mut values);
                assert_eq!(nested.mutation_bind_count(backend), values.len() - 1);
                if backend == DatabaseBackend::Postgres {
                    for slot in ["$2", "$3", "$4"] {
                        assert_eq!(sql.matches(slot).count(), 2);
                    }
                    assert_eq!(values.len(), 4);
                }
            }
        }
    }

    #[test]
    fn ordinary_read_rendered_bind_boundaries_preserve_cursor_and_count_semantics() {
        let schema = schema();
        let collection = schema.resolve_collection(&collection_id("items")).unwrap();
        let name = schema
            .resolve_field(&collection, &field_id("name"))
            .unwrap();
        let note = schema
            .resolve_field(&collection, &field_id("note"))
            .unwrap();
        let projection = schema
            .resolve_projection(&collection, std::slice::from_ref(&name))
            .unwrap();
        let limits = RuntimeQueryLimits::default();
        let suffix = schema
            .runtime_compare(
                &collection,
                &name,
                RuntimeScalarOperator::EndsWith,
                RuntimeValue::String("雪".into()),
                limits,
            )
            .unwrap();
        let order = schema
            .runtime_order(
                &collection,
                Some(vec![RuntimeOrderInput {
                    field: note,
                    direction: RuntimeOrderDirection::Asc,
                    nulls: RuntimeNullPlacement::Last,
                }]),
                limits,
            )
            .unwrap();
        assert_eq!(order.terms.len(), 2); // requested nullable term plus unique PK tie-breaker
        let mut request = schema
            .runtime_read_request(
                &collection,
                &projection,
                Some(suffix),
                order,
                RuntimePageRequest::first(2, None),
                true,
                limits,
            )
            .unwrap();
        for backend in [DatabaseBackend::Sqlite, DatabaseBackend::Postgres] {
            request.limits.max_bind_parameters = 1;
            let result = render_request(&request, backend);
            if backend == DatabaseBackend::Sqlite {
                assert_eq!(
                    result.unwrap_err().code(),
                    RuntimeQueryErrorCode::ResourceLimit
                );
            } else {
                let (_, values, count, _) = result.unwrap();
                assert_eq!(values.len(), 1);
                assert_eq!(count.unwrap().1.len(), 1);
            }
            request.limits.max_bind_parameters = 2;
            let (_, values, count, _) = render_request(&request, backend).unwrap();
            assert_eq!(count.unwrap().1.len(), values.len());
        }
        request.predicate = None;
        for nullable in [false, true] {
            let cursor = encode_cursor(
                &request,
                vec![
                    if nullable {
                        RuntimeValue::Null
                    } else {
                        RuntimeValue::String("mid".into())
                    },
                    RuntimeValue::Integer(2),
                ],
                None,
            )
            .unwrap();
            for backward in [false, true] {
                request.page = if backward {
                    RuntimePageRequest::last(2, Some(cursor.clone()))
                } else {
                    RuntimePageRequest::first(2, Some(cursor.clone()))
                };
                for backend in [DatabaseBackend::Sqlite, DatabaseBackend::Postgres] {
                    request.limits.max_bind_parameters = 2;
                    let result = render_request(&request, backend);
                    if nullable {
                        assert_eq!(result.unwrap().1.len(), 1);
                    } else {
                        assert_eq!(
                            result.unwrap_err().code(),
                            RuntimeQueryErrorCode::ResourceLimit
                        );
                    }
                    request.limits.max_bind_parameters = 3;
                    let (_, values, count, reversed) = render_request(&request, backend).unwrap();
                    assert_eq!(values.len(), if nullable { 1 } else { 3 });
                    assert!(count.unwrap().1.is_empty()); // count excludes pagination, unchanged
                    assert_eq!(reversed, backward);
                }
            }
        }
    }

    /// Only a nullable column is rendered with a null rank and null checks, and the
    /// order and the cursor predicate agree on which columns those are.
    #[test]
    fn null_handling_is_rendered_only_for_nullable_columns() {
        let schema = schema();
        let collection = schema.resolve_collection(&collection_id("items")).unwrap();
        let limits = RuntimeQueryLimits::default();
        let term = |id: &str, direction, nulls| RuntimeOrderInput {
            field: schema.resolve_field(&collection, &field_id(id)).unwrap(),
            direction,
            nulls,
        };
        let order = schema
            .runtime_order(
                &collection,
                Some(vec![
                    term(
                        "note",
                        RuntimeOrderDirection::Asc,
                        RuntimeNullPlacement::Last,
                    ),
                    term(
                        "name",
                        RuntimeOrderDirection::Desc,
                        RuntimeNullPlacement::First,
                    ),
                ]),
                limits,
            )
            .unwrap();
        let name = schema
            .resolve_field(&collection, &field_id("name"))
            .unwrap();
        let mut request = schema
            .runtime_read_request(
                &collection,
                &schema.resolve_projection(&collection, &[name]).unwrap(),
                None,
                order,
                RuntimePageRequest::first(2, None),
                false,
                limits,
            )
            .unwrap();
        let cursor = encode_cursor(
            &request,
            vec![
                RuntimeValue::String("n".into()),
                RuntimeValue::String("mid".into()),
                RuntimeValue::Integer(2),
            ],
            None,
        )
        .unwrap();
        for (page, predicate, order) in [
            (
                RuntimePageRequest::first(2, Some(cursor.clone())),
                "(((note COLLATE BINARY IS NULL OR note COLLATE BINARY > ?)) \
                 OR (note COLLATE BINARY = ? AND (name COLLATE BINARY IS NULL OR name COLLATE BINARY < ?)) \
                 OR (note COLLATE BINARY = ? AND name COLLATE BINARY = ? AND id > ?))",
                "CASE WHEN note COLLATE BINARY IS NULL THEN 1 ELSE 0 END ASC, \
                 note COLLATE BINARY ASC, name COLLATE BINARY DESC, id ASC",
            ),
            (
                RuntimePageRequest::last(2, Some(cursor)),
                "(((note COLLATE BINARY IS NOT NULL AND note COLLATE BINARY < ?)) \
                 OR (note COLLATE BINARY = ? AND name COLLATE BINARY > ?) \
                 OR (note COLLATE BINARY = ? AND name COLLATE BINARY = ? AND (id IS NULL OR id < ?)))",
                "CASE WHEN note COLLATE BINARY IS NULL THEN 0 ELSE 1 END ASC, \
                 note COLLATE BINARY DESC, name COLLATE BINARY ASC, id DESC",
            ),
        ] {
            request.page = page;
            let (sql, values, _, _) = render_request(&request, DatabaseBackend::Sqlite).unwrap();
            let quoted = |text: &str| {
                ["note", "name", "id"]
                    .iter()
                    .fold(text.to_string(), |text, column| {
                        text.replace(column, &DatabaseBackend::Sqlite.quote_identifier(column))
                    })
            };
            let (_, rest) = sql.split_once(" WHERE ").unwrap();
            assert_eq!(
                rest,
                format!("{} ORDER BY {} LIMIT 3", quoted(predicate), quoted(order))
            );
            assert_eq!(values.len(), 6);
        }
    }

    /// The rendered runtime order is one a matching index supplies.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_matching_index_supplies_a_not_null_order() {
        use sqlx::Row;
        let schema = schema();
        let collection = schema.resolve_collection(&collection_id("items")).unwrap();
        let limits = RuntimeQueryLimits::default();
        let name = schema
            .resolve_field(&collection, &field_id("name"))
            .unwrap();
        let order = schema
            .runtime_order(
                &collection,
                Some(vec![RuntimeOrderInput {
                    field: name.clone(),
                    direction: RuntimeOrderDirection::Asc,
                    nulls: RuntimeNullPlacement::Last,
                }]),
                limits,
            )
            .unwrap();
        let mut request = schema
            .runtime_read_request(
                &collection,
                &schema.resolve_projection(&collection, &[name]).unwrap(),
                None,
                order,
                RuntimePageRequest::first(2, None),
                false,
                limits,
            )
            .unwrap();
        let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        for statement in [
            "CREATE TABLE runtime_items (id INTEGER NOT NULL PRIMARY KEY, name TEXT NOT NULL, note TEXT, data TEXT)",
            "CREATE INDEX runtime_items_name ON runtime_items (name, id)",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }
        let cursor = encode_cursor(
            &request,
            vec![RuntimeValue::String("n".into()), RuntimeValue::Integer(2)],
            None,
        )
        .unwrap();
        for (page, seeks) in [
            (RuntimePageRequest::first(2, None), false),
            (RuntimePageRequest::last(2, None), false),
            (RuntimePageRequest::first(2, Some(cursor.clone())), true),
            (RuntimePageRequest::last(2, Some(cursor)), true),
        ] {
            request.page = page;
            let (sql, ..) = render_request(&request, DatabaseBackend::Sqlite).unwrap();
            let plan = sqlx::query(&format!("EXPLAIN QUERY PLAN {sql}"))
                .fetch_all(&pool)
                .await
                .unwrap()
                .iter()
                .map(|row| row.get::<String, _>("detail"))
                .collect::<Vec<_>>()
                .join("; ");
            assert!(
                plan.contains("INDEX runtime_items_name") && !plan.contains("TEMP B-TREE"),
                "{plan}"
            );
            // A resumed page starts the index search at its position.
            assert_eq!(plan.contains("SEARCH"), seeks, "{plan}");
        }
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn expanded_cursor_budget_rejects_before_lazy_pool_connection() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let schema = schema();
        let collection = schema.resolve_collection(&collection_id("items")).unwrap();
        let name = schema
            .resolve_field(&collection, &field_id("name"))
            .unwrap();
        let limits = RuntimeQueryLimits {
            // One short of the bound on `name`, its two comparisons and the key.
            max_bind_parameters: 3,
            ..Default::default()
        };
        let order = schema
            .runtime_order(
                &collection,
                Some(vec![RuntimeOrderInput {
                    field: name.clone(),
                    direction: RuntimeOrderDirection::Asc,
                    nulls: RuntimeNullPlacement::Last,
                }]),
                limits,
            )
            .unwrap();
        let mut request = schema
            .runtime_read_request(
                &collection,
                &schema.resolve_projection(&collection, &[name]).unwrap(),
                None,
                order,
                RuntimePageRequest::first(2, None),
                true,
                limits,
            )
            .unwrap();
        let cursor = encode_cursor(
            &request,
            vec![RuntimeValue::String("mid".into()), RuntimeValue::Integer(2)],
            None,
        )
        .unwrap();
        request.page = RuntimePageRequest::first(2, Some(cursor));
        let connections = Arc::new(AtomicUsize::new(0));
        let observed = connections.clone();
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .after_connect(move |_, _| {
                let observed = observed.clone();
                Box::pin(async move {
                    observed.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            })
            .connect_lazy("sqlite::memory:")
            .unwrap();
        let database = crate::db::Database::<super::super::SqliteBackend>::new(pool);
        assert_eq!(
            database
                .execute_runtime_read(&request, None)
                .await
                .unwrap_err()
                .code(),
            RuntimeQueryErrorCode::ResourceLimit
        );
        assert_eq!(connections.load(Ordering::SeqCst), 0);
        request.limits.max_bind_parameters = 4;
        assert_eq!(
            database
                .execute_runtime_read(&request, None)
                .await
                .unwrap_err()
                .code(),
            RuntimeQueryErrorCode::BackendExecution
        );
        assert_eq!(connections.load(Ordering::SeqCst), 1);
        database.pool().close().await;
    }

    #[test]
    fn renderer_quotes_handles_and_binds_hostile_values() {
        let schema = schema();
        let collection = schema.resolve_collection(&collection_id("items")).unwrap();
        let name = schema
            .resolve_field(&collection, &field_id("name"))
            .unwrap();
        let projection = schema
            .resolve_projection(&collection, std::slice::from_ref(&name))
            .unwrap();
        let limits = RuntimeQueryLimits::default();
        let hostile = "x' OR 1=1 -- %_ ? $1 \0 雪";
        let filter = schema
            .runtime_compare(
                &collection,
                &name,
                RuntimeScalarOperator::Contains,
                RuntimeValue::String(hostile.to_string()),
                limits,
            )
            .unwrap();
        let order = schema.runtime_order(&collection, None, limits).unwrap();
        let request = schema
            .runtime_read_request(
                &collection,
                &projection,
                Some(filter),
                order,
                RuntimePageRequest::first(5, None),
                false,
                limits,
            )
            .unwrap();
        for backend in [DatabaseBackend::Sqlite, DatabaseBackend::Postgres] {
            let (sql, values, count, _) = render_request(&request, backend).unwrap();
            assert!(sql.contains(&backend.quote_identifier("runtime_items")));
            assert!(sql.contains(&backend.quote_identifier("name")));
            assert!(!sql.contains(hostile));
            assert_eq!(values, vec![SqlValue::String(hostile.to_string())]);
            assert!(count.is_none());
        }
        let debug = format!("{request:?}");
        assert!(!debug.contains(hostile));
        assert!(!debug.contains("runtime_items"));
    }

    #[test]
    fn operator_and_resource_validation_is_fail_closed() {
        let schema = schema();
        let collection = schema.resolve_collection(&collection_id("items")).unwrap();
        let name = schema
            .resolve_field(&collection, &field_id("name"))
            .unwrap();
        let data = schema
            .resolve_field(&collection, &field_id("data"))
            .unwrap();
        let limits = RuntimeQueryLimits::default();
        assert_eq!(
            schema
                .runtime_compare(
                    &collection,
                    &data,
                    RuntimeScalarOperator::Eq,
                    RuntimeValue::Json(serde_json::json!({"a": 1})),
                    limits,
                )
                .unwrap_err()
                .code(),
            RuntimeQueryErrorCode::UnsupportedOperator
        );
        assert_eq!(
            schema
                .runtime_compare(
                    &collection,
                    &name,
                    RuntimeScalarOperator::Eq,
                    RuntimeValue::Integer(1),
                    limits,
                )
                .unwrap_err()
                .code(),
            RuntimeQueryErrorCode::InvalidFilter
        );
        let leaf = schema
            .runtime_is_null(&collection, &name, true, limits)
            .unwrap();
        let shallow = schema.runtime_not(&collection, leaf, limits).unwrap();
        let restricted = RuntimeQueryLimits {
            max_predicate_depth: 2,
            ..limits
        };
        assert_eq!(
            schema
                .runtime_not(&collection, shallow, restricted)
                .unwrap_err()
                .code(),
            RuntimeQueryErrorCode::ResourceLimit
        );
        let empty_and = schema.runtime_and(&collection, vec![], limits).unwrap();
        let empty_or = schema.runtime_or(&collection, vec![], limits).unwrap();
        assert!(matches!(empty_and.expr, PredicateExpr::Constant(true)));
        assert!(matches!(empty_or.expr, PredicateExpr::Constant(false)));
    }
}
