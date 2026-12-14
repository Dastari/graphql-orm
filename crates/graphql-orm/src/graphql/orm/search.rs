use super::core::{SearchIndexDef, SearchWeight, SqlValue};
use super::dialect::{DatabaseBackend, SqlDialect};
use super::query::{
    DatabaseEntity, DatabaseFilter, DatabaseOrderBy, DatabaseSearchSchema, EntityQuery, FromSqlRow,
    PageInput, PaginationConfig, PoolProvider,
};
use super::{DbAuthContext, OrmBackend, WriteBackend};
use crate::graphql::filters::{SearchInput, SearchMode};
use crate::graphql::pagination::{PageInfo, encode_cursor};
use std::any::Any;
use std::marker::PhantomData;

/// One weighted text fragment inside a generated search document.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchDocumentChunk {
    /// Where the text came from.
    pub source: SearchDocumentSource,
    /// Importance of the fragment (`A` highest, `D` lowest). The fallback scorer multiplies
    /// matches in it by [`SearchWeight::score_multiplier`].
    pub weight: SearchWeight,
    /// The fragment's text. Fragments that are empty or only whitespace are skipped when
    /// the document text is joined.
    pub text: String,
}

/// Origin of a generated search document chunk.
#[derive(Clone, Debug, PartialEq)]
pub enum SearchDocumentSource {
    /// Text came from a local entity field.
    Field {
        /// Rust name of the entity field the text came from (the placeholder `runtime`
        /// for runtime-schema collections).
        field_name: &'static str,
    },
    /// Text came from a configured JSON path on a local entity field.
    JsonPath {
        /// Rust name of the JSON entity field the text came from (the placeholder
        /// `runtime` for runtime-schema collections).
        field_name: &'static str,
        /// JSON path configured on the search index for that field.
        path: &'static str,
    },
    /// Text came from a configured relation field.
    RelationField {
        /// Relation field on this entity.
        relation_field: &'static str,
        /// Field on the related entity whose text was used.
        target_field: &'static str,
    },
}

/// Denormalized search document for one entity row.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchDocument {
    /// Stable text key of the entity row, as [`SearchableEntity::search_key`] returns it.
    pub entity_pk: String,
    /// The same key as JSON, for rebuilds and diagnostics.
    pub entity_pk_json: serde_json::Value,
    /// Weighted fragments in the order the entity emitted them.
    pub chunks: Vec<SearchDocumentChunk>,
}

impl SearchDocument {
    /// Concatenate all non-empty chunks into one document string.
    pub fn document_text(&self) -> String {
        self.chunks
            .iter()
            .map(|chunk| chunk.text.as_str())
            .filter(|text| !text.trim().is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Concatenate non-empty chunks that use the requested search weight.
    pub fn text_for_weight(&self, weight: SearchWeight) -> String {
        self.chunks
            .iter()
            .filter(|chunk| chunk.weight == weight)
            .map(|chunk| chunk.text.as_str())
            .filter(|text| !text.trim().is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// One scored search result returned by generated Rust search helpers.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchHit<T> {
    /// Relevance score. Higher ranks first. It is the database's native search score when
    /// the backend ranks in SQL, or the deterministic fallback score otherwise, so scores
    /// compare only within one backend and one search.
    pub score: f64,
    /// The matching entity.
    pub entity: T,
}

/// GraphQL connection edge for generated search resolvers.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchConnectionEdge<T> {
    /// Opaque cursor encoding the edge's offset position in the result.
    pub cursor: String,
    /// Relevance score, as for [`SearchHit::score`].
    pub score: f64,
    /// The matching entity.
    pub node: T,
}

/// GraphQL-style connection returned by generated search resolvers.
#[derive(Clone, Debug)]
pub struct SearchConnection<T> {
    /// The page's edges, in result order.
    pub edges: Vec<SearchConnectionEdge<T>>,
    /// Paging information for the page.
    pub page_info: PageInfo,
}

/// Options for explicit search document rebuilds.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchRebuildOptions {
    /// Number of entity rows processed per rebuild batch.
    pub batch_size: usize,
    /// Whether rebuilds should delete search rows without matching entity rows.
    pub delete_orphans: bool,
}

impl Default for SearchRebuildOptions {
    fn default() -> Self {
        Self {
            batch_size: 500,
            delete_orphans: true,
        }
    }
}

/// Trait implemented by generated entities that have full-text search metadata.
pub trait SearchableEntity: DatabaseSearchSchema {
    /// Whether [`Self::search_key`] is the binary-key encoding
    /// ([`super::binary_key_id`], `bin:<lowercase hex>`) rather than the key's
    /// text. Native search joins documents to their rows by rendering the key
    /// the same way in SQL, so this must agree with `search_key`.
    #[doc(hidden)]
    const SEARCH_KEY_IS_BINARY: bool = false;

    /// Physical columns projected before joining PostgreSQL RLS search documents.
    #[doc(hidden)]
    const POSTGRES_SEARCH_BASE_COLUMNS: &'static [&'static str] = &[];

    /// Helper join key chosen to leave the entity's projected names available.
    #[doc(hidden)]
    const SEARCH_KEY_COLUMN: &'static str = "__gom_search_pk";

    /// Score column chosen to leave the entity's projected names available.
    #[doc(hidden)]
    const SEARCH_SCORE_COLUMN: &'static str = "__gom_search_score";

    /// Entity columns, qualified in generated projections for the native join.
    #[doc(hidden)]
    fn search_projection() -> &'static [&'static str]
    where
        Self: DatabaseEntity,
    {
        Self::column_names()
    }

    /// Stable text key used in denormalized search tables.
    fn search_key(&self) -> String;
    /// JSON representation of the entity key for rebuild and diagnostics.
    fn search_key_json(&self) -> serde_json::Value;
    /// Build the current denormalized search document for this entity value.
    fn search_document(&self) -> SearchDocument;

    /// Authorization requirements of the entity's relation search sources.
    ///
    /// Generated entities report the relation field, the target entity and
    /// every copied target field. `None` means the requirements are unknown;
    /// searching an entity with relation sources then fails closed.
    #[doc(hidden)]
    fn search_relation_source_policies() -> Option<Vec<super::SearchSourcePolicy>> {
        None
    }

    /// Apply each relation search source's target traversal requirement
    /// (auth mode and operation scopes) to a GraphQL search request.
    ///
    /// Generated entities check every `search_relation` target. The default
    /// refuses an entity that has relation search sources.
    #[doc(hidden)]
    fn authorize_search_relation_targets(
        _ctx: &async_graphql::Context<'_>,
    ) -> async_graphql::Result<()> {
        if Self::search_index().is_some_and(|index| !index.relations.is_empty()) {
            Err(crate::graphql::errors::OrmPublicError::forbidden().into_graphql_error())
        } else {
            Ok(())
        }
    }

    /// Evaluate per-hit field read policies on rows referenced by this entity's
    /// `search_relation` declarations across a batch of candidate hits.
    ///
    /// Generated entities batch-load matching target rows per relation per
    /// candidate batch for any relation whose copied target fields are not
    /// declared row-independent, and evaluate their field policies against each
    /// matched target record. The default fails closed when the entity declares
    /// relation search sources.
    #[doc(hidden)]
    fn authorize_search_relation_hits<'a, B: OrmBackend>(
        hits: &'a [&'a Self],
        _db: &'a crate::db::Database<B>,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _auth: Option<&'a DbAuthContext>,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<Vec<bool>>>
    where
        Self: Sized + Send + Sync,
    {
        Box::pin(async move {
            if Self::search_index().is_some_and(|index| !index.relations.is_empty()) {
                Err(crate::graphql::errors::OrmPublicError::new(
                    crate::graphql::errors::OrmErrorCode::AuthorizationMisconfigured,
                )
                .with_internal(
                    "search_relation entity does not implement per-hit relation field authorization",
                )
                .into_graphql_error())
            } else {
                Ok(vec![true; hits.len()])
            }
        })
    }

    /// Evaluate per-hit field read policies on rows referenced by this entity's
    /// `search_relation` declarations for a single candidate hit.
    ///
    /// Delegates to [`Self::authorize_search_relation_hits`].
    #[doc(hidden)]
    fn authorize_search_relation_hit<'a, B: OrmBackend>(
        &'a self,
        db: &'a crate::db::Database<B>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        auth: Option<&'a DbAuthContext>,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<bool>>
    where
        Self: Sized + Send + Sync,
    {
        Box::pin(async move {
            let hits = [self];
            let allowed = Self::authorize_search_relation_hits(&hits, db, ctx, auth).await?;
            Ok(allowed.into_iter().next().unwrap_or(false))
        })
    }
}

/// Longest identifier PostgreSQL keeps. It truncates a longer one silently,
/// so two helper tables whose names agree in their first 63 bytes would be
/// one table.
const MAX_SEARCH_TABLE_NAME_BYTES: usize = 63;

/// Hexadecimal digits of the digest that ends a bounded helper table name.
const SEARCH_TABLE_DIGEST_DIGITS: usize = 16;

/// Whether `name` ends the way a bounded helper table name does: `_` and 16
/// lowercase hexadecimal digits.
fn ends_like_a_digest(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() > SEARCH_TABLE_DIGEST_DIGITS
        && bytes[bytes.len() - SEARCH_TABLE_DIGEST_DIGITS - 1] == b'_'
        && bytes[bytes.len() - SEARCH_TABLE_DIGEST_DIGITS..]
            .iter()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Return the managed PostgreSQL/fallback search table name for a base table.
///
/// The name is `__graphql_orm_search_<table>` when that fits PostgreSQL's
/// 63-byte identifier limit (a base table name of up to 42 bytes) and the
/// base table name does not itself end in `_` and 16 lowercase hexadecimal
/// digits. Every other base table gets a digest name: as much of
/// `__graphql_orm_search_<table>` as fits in 46 bytes, then `_` and 16
/// hexadecimal digits of the SHA-256 of the whole base table name.
///
/// A plain name therefore never ends like a digest name, so a short base
/// table can never be given the helper name of a long one, and the result is
/// always at most 63 bytes. The mapping is not injective past that: two base
/// table names whose sanitized forms are equal (`a-b` and `a_b`), or that
/// differ only in a case the backend ignores, still share a helper name.
/// Planning a schema that holds both, or creating one while the other's
/// helper table exists, is refused with [`SearchHelperTableConflict`]
/// (`TargetCollision` for runtime migrations) before any statement runs.
pub fn search_table_name(table_name: &str) -> String {
    let base = sanitize_search_name(table_name);
    let name = format!("__graphql_orm_search_{base}");
    // A digest name is the prefix, part of the base, `_` and the digest, so
    // only a base that itself ends that way could equal one.
    if name.len() <= MAX_SEARCH_TABLE_NAME_BYTES && !ends_like_a_digest(&base) {
        return name;
    }
    use sha2::Digest;
    let digest = sha2::Sha256::digest(table_name.as_bytes());
    let suffix = super::core::encode_hex_lower(&digest[..SEARCH_TABLE_DIGEST_DIGITS / 2]);
    // Sanitized names are ASCII, so any byte offset is a character boundary.
    let kept = (MAX_SEARCH_TABLE_NAME_BYTES - suffix.len() - 1).min(name.len());
    format!("{}_{suffix}", &name[..kept])
}

/// A search index was not created because the helper table it needs already
/// belongs to something else.
///
/// Either two base tables of one target or plan map to the same helper table
/// (`other_table` names the second), or a table of that name already exists
/// in the database and the search metadata does not record it for this base
/// table (`other_table` is `None`). Names are compared as the backend
/// compares the identifiers the ORM writes: without regard to ASCII case on
/// SQLite and for PostgreSQL's unquoted helper names. The refusal comes before any statement of
/// the plan runs; nothing was changed. Read it from a planning or apply error
/// with [`SearchHelperTableConflict::from_error`]; runtime (owned) migrations
/// report it as `TargetCollision` with the helper table as the subject.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHelperTableConflict {
    /// The helper table name both parties need.
    pub helper_table: String,
    /// The base table whose search index was being created.
    pub table: String,
    /// The other base table of the same plan, when the plan itself collides.
    pub other_table: Option<String>,
}

impl std::fmt::Display for SearchHelperTableConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.other_table {
            Some(other) => write!(
                f,
                "search indexes of tables {} and {} both need the helper table {}; nothing was changed",
                self.table, other, self.helper_table
            ),
            None => write!(
                f,
                "the search index of table {} needs the helper table {}, which already exists and is not recorded for that table; nothing was changed",
                self.table, self.helper_table
            ),
        }
    }
}

impl std::error::Error for SearchHelperTableConflict {}

impl SearchHelperTableConflict {
    /// The conflict carried by `error`, if that is what it reports.
    pub fn from_error(error: &crate::Error) -> Option<&Self> {
        match error {
            sqlx::Error::Decode(source) => source.downcast_ref::<Self>(),
            _ => None,
        }
    }

    pub(crate) fn into_error(self) -> crate::Error {
        sqlx::Error::Decode(Box::new(self))
    }
}

/// Return the managed SQLite FTS5 table name for a base table.
pub fn sqlite_fts_table_name(table_name: &str) -> String {
    format!("__graphql_orm_fts_{}", sanitize_search_name(table_name))
}

/// Return the managed fallback token table name for a base table.
pub fn search_token_table_name(table_name: &str) -> String {
    format!(
        "__graphql_orm_search_token_{}",
        sanitize_search_name(table_name)
    )
}

/// Name of the shared search metadata table.
pub fn search_metadata_table_name() -> &'static str {
    "__graphql_orm_search_metadata"
}

/// Sanitize a table name for use in managed search helper table names.
pub fn sanitize_search_name(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

/// Normalize text for deterministic fallback search matching.
pub fn normalize_search_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut last_was_space = true;
    for ch in value.chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() {
            out.push(ch);
            last_was_space = false;
        } else if !last_was_space {
            out.push(' ');
            last_was_space = true;
        }
    }
    out.trim().to_string()
}

/// Tokenize text using the fallback tokenizer and minimum token length.
pub fn tokenize_search_text(value: &str, min_token_len: usize) -> Vec<String> {
    normalize_search_text(value)
        .split_whitespace()
        .filter(|token| token.chars().count() >= min_token_len)
        .map(str::to_string)
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SearchJsonPathSegment<'a> {
    Field(&'a str),
    ArrayWildcard,
}

fn parse_search_json_path(path: &str) -> Result<Vec<SearchJsonPathSegment<'_>>, String> {
    if !path.starts_with('$') {
        return Err("search_json path must start with `$`".to_string());
    }

    let mut segments = Vec::new();
    let mut index = 1;
    while index < path.len() {
        let remainder = &path[index..];
        if remainder.starts_with('.') {
            index += 1;
            let field_start = index;
            while index < path.len() {
                let ch = path[index..].chars().next().unwrap_or_default();
                if ch == '.' || ch == '[' {
                    break;
                }
                if !(ch.is_ascii_alphanumeric() || ch == '_' || ch == '-') {
                    return Err(format!(
                        "unsupported character `{ch}` in search_json path field"
                    ));
                }
                index += ch.len_utf8();
            }
            if field_start == index {
                return Err("search_json path field segments cannot be empty".to_string());
            }
            segments.push(SearchJsonPathSegment::Field(&path[field_start..index]));
        } else if remainder.starts_with("[*]") {
            segments.push(SearchJsonPathSegment::ArrayWildcard);
            index += 3;
        } else {
            return Err("unsupported search_json path syntax; supported forms include $.field, $.nested.field, $.array[*].field, and $[*].field".to_string());
        }
    }

    if segments.is_empty() {
        return Err("search_json path must select at least one field or wildcard".to_string());
    }

    Ok(segments)
}

/// Validate the portable JSON path syntax supported by `#[graphql_orm(search_json(...))]`.
///
/// Supported forms are intentionally small and backend-agnostic: `$.field`,
/// `$.nested.field`, `$.array[*].field`, and `$[*].field`. Field names may
/// contain ASCII letters, digits, underscores, and hyphens.
pub fn validate_search_json_path(path: &str) -> Result<(), String> {
    parse_search_json_path(path).map(|_| ())
}

/// Extract searchable text from a JSON value using the portable search JSON path syntax.
///
/// Missing paths, nulls, non-string scalar values, non-array wildcard inputs,
/// and unsupported path syntax return an empty string. Multiple string matches
/// are joined with spaces.
pub fn search_json_path_text(value: &serde_json::Value, path: &str) -> String {
    let Ok(segments) = parse_search_json_path(path) else {
        return String::new();
    };
    let mut current = vec![value];
    for segment in segments {
        let mut next = Vec::new();
        match segment {
            SearchJsonPathSegment::Field(field) => {
                for value in current {
                    if let Some(child) = value.as_object().and_then(|object| object.get(field)) {
                        next.push(child);
                    }
                }
            }
            SearchJsonPathSegment::ArrayWildcard => {
                for value in current {
                    if let Some(items) = value.as_array() {
                        next.extend(items.iter());
                    }
                }
            }
        }
        if next.is_empty() {
            return String::new();
        }
        current = next;
    }

    current
        .into_iter()
        .filter_map(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn query_tokens(input: &SearchInput, min_token_len: usize) -> Vec<String> {
    tokenize_search_text(&input.query, min_token_len)
}

/// Compute a deterministic fallback score for a query against one search document.
pub fn fallback_score_document(
    input: &SearchInput,
    document: &SearchDocument,
    min_token_len: usize,
) -> f64 {
    let mode = input.mode.unwrap_or_default();
    let query = normalize_search_text(&input.query);
    if query.is_empty() {
        return 0.0;
    }

    match mode {
        SearchMode::Phrase => {
            let mut score = 0.0;
            for chunk in &document.chunks {
                if normalize_search_text(&chunk.text).contains(&query) {
                    score += chunk.weight.score_multiplier();
                }
            }
            score
        }
        SearchMode::Prefix => {
            let prefixes = query_tokens(input, min_token_len);
            if prefixes.is_empty() {
                return 0.0;
            }
            let mut score = 0.0;
            for chunk in &document.chunks {
                let tokens = tokenize_search_text(&chunk.text, min_token_len);
                for prefix in &prefixes {
                    let matches = tokens
                        .iter()
                        .filter(|token| token.starts_with(prefix))
                        .count();
                    score += matches as f64 * chunk.weight.score_multiplier();
                }
            }
            score
        }
        SearchMode::Plain | SearchMode::Web => {
            let tokens = query_tokens(input, min_token_len);
            if tokens.is_empty() {
                return 0.0;
            }
            let mut score = 0.0;
            for chunk in &document.chunks {
                let chunk_tokens = tokenize_search_text(&chunk.text, min_token_len);
                for token in &tokens {
                    let frequency = chunk_tokens
                        .iter()
                        .filter(|candidate| *candidate == token)
                        .count();
                    score += frequency as f64 * chunk.weight.score_multiplier();
                }
            }
            score
        }
    }
}

/// Convert a search input into a SQLite FTS5 query string.
pub fn sqlite_fts_query(input: &SearchInput, min_token_len: usize) -> String {
    match input.mode.unwrap_or_default() {
        SearchMode::Phrase => format!("\"{}\"", input.query.replace('"', "\"\"")),
        SearchMode::Prefix => tokenize_search_text(&input.query, min_token_len)
            .into_iter()
            .map(|token| format!("{token}*"))
            .collect::<Vec<_>>()
            .join(" "),
        SearchMode::Plain | SearchMode::Web => {
            tokenize_search_text(&input.query, min_token_len).join(" ")
        }
    }
}

/// Return the PostgreSQL tsquery function used for a search mode.
pub fn postgres_tsquery_function(mode: SearchMode) -> &'static str {
    match mode {
        SearchMode::Plain => "plainto_tsquery",
        SearchMode::Phrase => "phraseto_tsquery",
        SearchMode::Web => "websearch_to_tsquery",
        SearchMode::Prefix => "to_tsquery",
    }
}

/// Convert a prefix-mode search input into a PostgreSQL `to_tsquery` string.
pub fn postgres_prefix_query(input: &SearchInput, min_token_len: usize) -> String {
    tokenize_search_text(&input.query, min_token_len)
        .into_iter()
        .map(|token| format!("{token}:*"))
        .collect::<Vec<_>>()
        .join(" & ")
}

fn native_search_can_fallback(index: &SearchIndexDef, error: &sqlx::Error) -> bool {
    if !index.fallback_enabled {
        return false;
    }
    let message = error.to_string().to_ascii_lowercase();
    message.contains("no such table")
        || message.contains("no such module")
        || message.contains("does not exist")
        || message.contains("undefined table")
}

/// Builder returned by generated `Entity::search(...)` helpers.
pub struct EntitySearchQuery<'a, T, W, B: OrmBackend> {
    pool: &'a B::Pool,
    search: SearchInput,
    query: EntityQuery<T, B>,
    pagination_config: super::ClientPaginationConfig,
    /// The limit set through [`Self::limit`], checked rather than clamped.
    explicit_limit: Option<i64>,
    /// Whether the page offset was set by trusted code through
    /// [`Self::offset`]. Only a client page offset ([`Self::paginate`] or a
    /// GraphQL page) is bounded by `ClientPaginationConfig::with_max_offset`.
    builder_offset: bool,
    _where: PhantomData<W>,
}

/// A policy-aware full-text search builder for repository entities.
///
/// Limit/offset bound returned hits. When the row policy decides rows in Rust,
/// they count visible hits, and a page is complete or the search fails with
/// `PAGE_LIMIT_EXCEEDED`. Native search reads ranked batches, at most
/// [`PaginationConfig::max_scanned_rows`] hits; fallback search reads at most
/// that many candidates plus one, once, and pages the ranked set in memory. This explicit
/// `fetch_all` boundary can materialize fallback candidates before
/// authorization; it is not the bounded generated GraphQL search executor.
///
/// This wrapper keeps the raw backend pool out of the generated repository
/// surface and applies entity, row, and field authorization to every returned
/// entity. It deliberately exposes only record-oriented search results; the
/// GraphQL connection helper remains part of the GraphQL-enabled surface.
pub struct RepositorySearchQuery<'a, T, W, B: OrmBackend> {
    db: &'a crate::db::Database<B>,
    auth: Option<DbAuthContext>,
    query: EntitySearchQuery<'a, T, W, B>,
    limit: Option<i64>,
    offset: i64,
    max_scanned_rows: Option<i64>,
}

impl<'a, T, W, B> RepositorySearchQuery<'a, T, W, B>
where
    B: OrmBackend,
    T: super::Entity + SearchableEntity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    W: DatabaseFilter + Clone + Send + Sync + 'static,
{
    /// Create a repository search associated with `db`.
    pub fn new(db: &'a crate::db::Database<B>, search: SearchInput) -> Self {
        Self {
            db,
            auth: None,
            query: EntitySearchQuery::new(db.pool(), search)
                .client_pagination_config(db.client_pagination_config()),
            limit: None,
            offset: 0,
            max_scanned_rows: None,
        }
    }

    /// Apply transaction-style database authorization to this search.
    pub fn with_auth(mut self, auth: Option<&DbAuthContext>) -> Self {
        self.auth = auth.cloned();
        self
    }

    /// Add a generated typed filter.
    pub fn filter(mut self, filter: W) -> Self {
        self.query = self.query.filter(filter);
        self
    }

    /// Add a generated deterministic ordering expression.
    pub fn order_by<O>(mut self, order: O) -> Self
    where
        O: DatabaseOrderBy,
    {
        self.query = self.query.order_by(order);
        self
    }

    /// Add ordering terms in the order given: the first pair is the primary
    /// sort key. Each pair is one generated orderable field and a direction,
    /// and is applied exactly as one [`Self::order_by`] call, so the same
    /// orderable-field and read-policy checks apply and it composes with
    /// other ordering calls in call order.
    ///
    /// Use this, or chained `order_by` calls, when precedence matters: one
    /// generated `OrderByInput` value with several fields set always sorts in
    /// the entity's field declaration order.
    pub fn order_by_fields<K>(
        mut self,
        fields: impl IntoIterator<Item = (K, super::OrderDirection)>,
    ) -> Self
    where
        K: super::DatabaseOrderField,
    {
        for (field, direction) in fields {
            self = self.order_by(field.order(direction));
        }
        self
    }

    /// Apply the entity's declared default ordering after relevance.
    pub fn default_order(mut self) -> Self {
        self.query = self.query.default_order();
        self
    }

    /// Return at most `limit` hits, exactly. A limit above the database's
    /// maximum page limit fails with `PAGE_LIMIT_EXCEEDED` instead of being
    /// reduced.
    pub fn limit(mut self, limit: i64) -> Self {
        self.query = self.query.limit(limit);
        self.limit = Some(limit);
        self
    }

    /// Set a non-negative offset, counted over visible hits when the row
    /// policy decides rows in Rust.
    pub fn offset(mut self, offset: i64) -> Self {
        self.query = self.query.offset(offset.max(0));
        self.offset = offset.max(0);
        self
    }

    /// Override the row scan budget for this search only; see
    /// [`PaginationConfig::max_scanned_rows`]. A negative `budget` is treated
    /// as `0`.
    pub fn with_max_scanned_rows(mut self, budget: i64) -> Self {
        self.max_scanned_rows = Some(budget.max(0));
        self
    }

    async fn hit_readable(&self, hit: &SearchHit<T>) -> crate::Result<bool> {
        let metadata = T::metadata();
        let record = hit.entity.repository_policy_record();
        if self.db.row_policy().is_some() && record.is_none() {
            return Err(crate::graphql::errors::sqlx_error_from_public(
                crate::graphql::errors::OrmPublicError::new(
                    crate::graphql::errors::OrmErrorCode::AuthorizationMisconfigured,
                )
                .with_internal(
                    "entity does not expose the generated repository policy-record capability",
                ),
            ));
        }
        self.db
            .can_read_row(
                None,
                metadata.entity_name,
                metadata.read_policy,
                super::EntityAccessSurface::Repository,
                record.unwrap_or(&hit.entity as &(dyn Any + Send + Sync)),
            )
            .await
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)
    }

    async fn ensure_hit_local_fields(&self, hit: &SearchHit<T>) -> crate::Result<()> {
        let metadata = T::metadata();
        let record = hit.entity.repository_policy_record();
        for field in T::repository_field_policies() {
            self.db
                .ensure_repository_readable_field(
                    None,
                    metadata.entity_name,
                    field.api_name,
                    field.read_policy,
                    record,
                )
                .await
                .map_err(crate::graphql::errors::sqlx_error_from_public)?;
        }
        let search_fields =
            super::read_authorization::row_dependent_local_search_source_field_policies::<T, B>(
                self.db,
            )
            .map_err(crate::graphql::errors::sqlx_error_from_public)?;
        for (field_name, policy_key) in search_fields {
            let already_checked = T::repository_field_policies()
                .iter()
                .any(|field| field.api_name == field_name && field.read_policy == policy_key);
            if already_checked {
                continue;
            }
            self.db
                .ensure_repository_readable_field(
                    None,
                    metadata.entity_name,
                    field_name,
                    policy_key,
                    record,
                )
                .await
                .map_err(crate::graphql::errors::sqlx_error_from_public)?;
        }
        Ok(())
    }

    async fn ensure_batch_relation_fields(&self, hits: &[SearchHit<T>]) -> crate::Result<()> {
        if hits.is_empty() {
            return Ok(());
        }
        if super::read_authorization::has_row_dependent_search_relation_sources::<T, B>(self.db)
            .map_err(crate::graphql::errors::sqlx_error_from_public)?
        {
            let hit_refs = hits.iter().map(|hit| &hit.entity).collect::<Vec<_>>();
            let allowed =
                T::authorize_search_relation_hits(&hit_refs, self.db, None, self.auth.as_ref())
                    .await
                    .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
            if allowed.len() != hits.len() || allowed.into_iter().any(|ok| !ok) {
                return Err(crate::graphql::errors::sqlx_error_from_public(
                    crate::graphql::errors::OrmPublicError::forbidden(),
                ));
            }
        }
        Ok(())
    }

    /// Keep the readable hits. Also reports whether any hit was refused.
    async fn readable_hits(
        &self,
        hits: Vec<SearchHit<T>>,
    ) -> crate::Result<(Vec<SearchHit<T>>, bool)> {
        let mut visible = Vec::with_capacity(hits.len());
        let mut refused = false;
        for hit in hits {
            if self.hit_readable(&hit).await? {
                self.ensure_hit_local_fields(&hit).await?;
                visible.push(hit);
            } else {
                refused = true;
            }
        }
        self.ensure_batch_relation_fields(&visible).await?;
        Ok((visible, refused))
    }

    /// Execute the search and return only policy-visible records.
    ///
    /// # Errors
    ///
    /// Returns a safe authorization, query-rendering, backend, or row-decoding
    /// error. Declared policies without their required providers fail closed.
    pub async fn fetch_all(self) -> crate::Result<Vec<SearchHit<T>>> {
        let metadata = T::metadata();
        self.db
            .ensure_entity_access(
                None,
                metadata.entity_name,
                metadata.read_policy,
                super::EntityAccessKind::Read,
                super::EntityAccessSurface::Repository,
            )
            .await
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
        super::read_authorization::authorize_repository_search_sources::<T, B>(self.db).await?;

        use super::query::{RowCheckMode, VisibleRowScan};
        // The search executors do not receive the read predicate, so the row
        // callback stays the authority.
        let mode =
            super::query::repository_read_plan::<T, B>(super::core::PolicyView::of(self.db), None)
                .await?;
        self.query.check_explicit_limit()?;
        // An empty page needs no read. Authorization, the read decision and
        // the limit are already checked, so a refused search is still refused.
        if self.limit == Some(0) {
            return Ok(Vec::new());
        }
        // Without a row check, or when no limit could make the page short, one
        // executor read serves the search, as before.
        if mode == RowCheckMode::Fixed
            || (mode == RowCheckMode::Authoritative && self.limit.is_none())
        {
            let hits = self
                .query
                .copy_with_page(self.query.query.page.clone(), self.query.pagination_config)
                .fetch_all_with_auth(self.auth.as_ref())
                .await?;
            return Ok(self.readable_hits(hits).await?.0);
        }

        let mut budget = self
            .db
            .pagination_config()
            .with_read_scan_budget(self.max_scanned_rows)
            .max_scanned_rows;
        if mode == RowCheckMode::Authoritative {
            // A bounded page under an SQL-authoritative decision is one
            // executor read, as without a row check. The scan budget applies
            // only if the row callback refuses a hit and the page is rescanned.
            let (hits, read) = self
                .query
                .copy_with_page(self.query.query.page.clone(), self.query.pagination_config)
                .fetch_all_with_auth_counted(self.auth.as_ref())
                .await?;
            let (visible, refused) = self.readable_hits(hits).await?;
            if !refused {
                return Ok(visible);
            }
            // The rescan shares one budget with the window already read.
            budget =
                budget.map(|budget| budget.saturating_sub(i64::try_from(read).unwrap_or(i64::MAX)));
        }

        // One budget covers the whole scan, with or without a limit.
        let mut scan = VisibleRowScan::new(self.offset, self.limit, budget);
        let mut visible = Vec::new();
        let mut native = false;
        while let Some(batch) = scan.next_batch()? {
            let page = self.query.copy_with_page(
                Some(PageInput {
                    limit: Some(batch.fetch),
                    offset: Some(batch.offset),
                }),
                PaginationConfig::unbounded().into(),
            );
            let hits = match page
                .try_fetch_native_observed(self.auth.as_ref(), Some(self.db))
                .await
            {
                Some(result) => result?,
                // Fallback ranking scores every candidate, so it cannot page
                // candidates in SQL. It reads a bounded candidate set once.
                None if !native => return self.fetch_fallback_visible(budget).await,
                None => return Err(search_strategy_changed()),
            };
            native = true;
            let fetched = hits.len();
            let mut examined = 0;
            let mut batch_visible = Vec::new();
            for hit in hits.into_iter().take(batch.examine) {
                if !scan.wants_more() {
                    break;
                }
                examined += 1;
                let readable = self.hit_readable(&hit).await?;
                if scan.record(readable) {
                    self.ensure_hit_local_fields(&hit).await?;
                    batch_visible.push(hit);
                }
            }
            self.ensure_batch_relation_fields(&batch_visible).await?;
            visible.extend(batch_visible);
            scan.finish_batch(batch, fetched, examined);
        }
        Ok(visible)
    }

    /// Apply `offset` and `limit` to the visible hits of a fallback search.
    ///
    /// Fallback ranking needs every candidate, so the search reads at most
    /// `budget + 1` candidate rows once, refuses with `PAGE_LIMIT_EXCEEDED`
    /// when more than `budget` exist, and scans the ranked set in memory.
    async fn fetch_fallback_visible(
        &self,
        budget: Option<i64>,
    ) -> crate::Result<Vec<SearchHit<T>>> {
        let cap = budget.map(|budget| budget.max(0).saturating_add(1));
        let candidates = self
            .query
            .query
            .fetch_candidates_with_auth(self.db, self.auth.as_ref(), 0, cap)
            .await?;
        if budget.is_some_and(|budget| {
            i64::try_from(candidates.len()).unwrap_or(i64::MAX) > budget.max(0)
        }) {
            return Err(super::query::scan_budget_exhausted());
        }
        let entities = candidates
            .into_iter()
            .filter_map(|(entity, matches)| matches.then_some(entity))
            .collect();
        let mut skip = self.offset;
        let mut visible = Vec::new();
        for hit in self.query.score_entities(entities) {
            if self
                .limit
                .is_some_and(|limit| i64::try_from(visible.len()).unwrap_or(i64::MAX) >= limit)
            {
                break;
            }
            if !self.hit_readable(&hit).await? {
                continue;
            }
            if skip > 0 {
                skip -= 1;
                continue;
            }
            self.ensure_hit_local_fields(&hit).await?;
            visible.push(hit);
        }
        self.ensure_batch_relation_fields(&visible).await?;
        Ok(visible)
    }
}

/// A scanned search switched between native and fallback execution.
fn search_strategy_changed() -> sqlx::Error {
    crate::graphql::errors::sqlx_error_from_public(
        crate::graphql::errors::OrmPublicError::new(
            crate::graphql::errors::OrmErrorCode::InternalError,
        )
        .with_internal("search execution strategy changed during a visible-row scan"),
    )
}

impl<'a, T, W, B> EntitySearchQuery<'a, T, W, B>
where
    B: OrmBackend,
    T: DatabaseEntity + SearchableEntity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    /// Create a search query builder for an entity, pool, and search input.
    pub fn new(pool: &'a B::Pool, search: SearchInput) -> Self {
        Self {
            pool,
            search,
            query: EntityQuery::new(),
            pagination_config: PaginationConfig::default().into(),
            explicit_limit: None,
            builder_offset: false,
            _where: PhantomData,
        }
    }

    /// A copy of this search with another page and pagination configuration.
    fn copy_with_page(
        &self,
        page: Option<PageInput>,
        pagination_config: super::ClientPaginationConfig,
    ) -> Self {
        let mut query = self.query.clone();
        query.page = page;
        Self {
            pool: self.pool,
            search: self.search.clone(),
            query,
            pagination_config,
            explicit_limit: self.explicit_limit,
            builder_offset: self.builder_offset,
            _where: PhantomData,
        }
    }

    /// Apply runtime pagination defaults and caps to connection-style search execution.
    ///
    /// The client page-offset maximum already set on this search (from the
    /// `Database` it was built on) is kept, because a `PaginationConfig`
    /// carries none; replace it with [`Self::client_pagination_config`].
    pub fn pagination_config(mut self, pagination_config: PaginationConfig) -> Self {
        self.pagination_config = super::ClientPaginationConfig::from(pagination_config)
            .with_max_offset(self.pagination_config.max_offset());
        self
    }

    /// Apply a client page policy, including opt-in oversized-limit refusal.
    pub fn client_pagination_config(mut self, config: super::ClientPaginationConfig) -> Self {
        self.pagination_config = config;
        self
    }

    /// Add a generated entity `where` filter to the search.
    pub fn filter(mut self, filter: W) -> Self
    where
        W: DatabaseFilter + Clone + Send + Sync + 'static,
    {
        self.query = self.query.filter_for_search(&filter);
        self
    }

    /// Add a generated order-by expression.
    pub fn order_by<O>(mut self, order: O) -> Self
    where
        O: DatabaseOrderBy,
    {
        self.query = self.query.order_by(&order);
        self
    }

    /// Add ordering terms in the order given: the first pair is the primary
    /// sort key. Each pair is one generated orderable field and a direction,
    /// and is applied exactly as one [`Self::order_by`] call, so the same
    /// orderable-field and read-policy checks apply and it composes with
    /// other ordering calls in call order.
    ///
    /// Use this, or chained `order_by` calls, when precedence matters: one
    /// generated `OrderByInput` value with several fields set always sorts in
    /// the entity's field declaration order.
    pub fn order_by_fields<K>(
        mut self,
        fields: impl IntoIterator<Item = (K, super::OrderDirection)>,
    ) -> Self
    where
        K: super::DatabaseOrderField,
    {
        for (field, direction) in fields {
            self = self.order_by(field.order(direction));
        }
        self
    }

    /// Apply the entity default sort after relevance where supported.
    pub fn default_order(mut self) -> Self {
        self.query = self.query.default_order();
        self
    }

    /// Return at most `limit` hits, exactly.
    ///
    /// A limit above the configured maximum page limit fails with
    /// `PAGE_LIMIT_EXCEEDED` instead of being reduced; see
    /// [`PaginationConfig::checked_explicit_limit`]. [`Self::paginate`]
    /// checks its limit the same way.
    pub fn limit(mut self, limit: i64) -> Self {
        let mut page = self.query.page.unwrap_or_default();
        page.limit = Some(limit);
        self.query.page = Some(page);
        self.explicit_limit = Some(limit);
        self
    }

    fn check_explicit_limit(&self) -> crate::Result<()> {
        // The opt-in refusals of an oversized client page; see
        // `ClientPaginationConfig::with_oversized_limit_refusal` and
        // `ClientPaginationConfig::with_max_offset`. An offset that trusted
        // code set with `offset(n)` is not a client offset.
        let page = self.query.page.as_ref();
        self.pagination_config
            .admit_client_limit(page.and_then(|page| page.limit))
            .map_err(crate::graphql::errors::sqlx_error_from_public)?;
        if !self.builder_offset {
            self.pagination_config
                .admit_client_offset(page.and_then(|page| page.offset))
                .map_err(crate::graphql::errors::sqlx_error_from_public)?;
        }
        if let Some(limit) = self.explicit_limit {
            self.pagination_config
                .checked_explicit_limit(limit)
                .map_err(crate::graphql::errors::sqlx_error_from_public)?;
        }
        Ok(())
    }

    /// Offset the returned hits. This is a trusted offset: the client
    /// offset bound (`DatabaseBuilder::max_page_offset`) does not apply.
    pub fn offset(mut self, offset: i64) -> Self {
        let mut page = self.query.page.unwrap_or_default();
        page.offset = Some(offset);
        self.query.page = Some(page);
        self.builder_offset = true;
        self
    }

    /// Read the offset/limit page `page`.
    ///
    /// Like [`Self::limit`], an explicit `page.limit` is honoured exactly or
    /// refused: a limit above the configured maximum page limit fails with
    /// `PAGE_LIMIT_EXCEEDED`, never a shorter page. Raise the maximum for one
    /// trusted search with [`Self::pagination_config`]. `page.offset` is a
    /// client offset: one above the configured maximum page offset
    /// (`DatabaseBuilder::max_page_offset`) is refused with
    /// `PAGE_LIMIT_EXCEEDED`; set a trusted offset with [`Self::offset`]
    /// instead. To apply GraphQL client page semantics to a client-supplied
    /// page, resolve it first with
    /// [`ClientPaginationConfig::resolve_client_page`](super::ClientPaginationConfig::resolve_client_page).
    pub fn paginate(mut self, page: PageInput) -> Self {
        self.query = self.query.paginate(&page);
        self.explicit_limit = page.limit;
        self.builder_offset = false;
        self
    }

    fn score_entities(&self, entities: Vec<T>) -> Vec<SearchHit<T>> {
        let min_token_len = T::search_index()
            .map(|index| index.min_token_len)
            .unwrap_or(2);
        let min_score = self.search.min_score.unwrap_or(0.0);
        let mut hits = entities
            .into_iter()
            .filter_map(|entity| {
                let score =
                    fallback_score_document(&self.search, &entity.search_document(), min_token_len);
                if score >= min_score && score > 0.0 {
                    Some(SearchHit { score, entity })
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        hits.sort_by(|left, right| {
            right
                .score
                .partial_cmp(&left.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        hits
    }

    async fn try_fetch_native(
        &self,
        auth: Option<&DbAuthContext>,
    ) -> Option<crate::Result<Vec<SearchHit<T>>>> {
        self.try_fetch_native_observed(auth, None).await
    }

    async fn try_fetch_native_observed(
        &self,
        auth: Option<&DbAuthContext>,
        observer: Option<&crate::db::Database<B>>,
    ) -> Option<crate::Result<Vec<SearchHit<T>>>> {
        let index = T::search_index()?;
        if let Err(error) = self.query.ensure_filter_valid() {
            return Some(Err(error));
        }
        if !index.enabled || self.query.requires_in_memory_filtering() {
            return None;
        }

        let rendered = match B::DIALECT {
            DatabaseBackend::Postgres => self.render_postgres_search(index, false, false),
            DatabaseBackend::Sqlite => self.render_sqlite_fts_search(index, false, false),
            DatabaseBackend::Mysql | DatabaseBackend::Mssql => return None,
        };

        let rows = match B::fetch_rows_with_auth(self.pool, &rendered.0, &rendered.1, auth).await {
            Ok(rows) => rows,
            Err(error) if native_search_can_fallback(index, &error) => {
                return None;
            }
            Err(error) => return Some(Err(error)),
        };

        if let Some(db) = observer {
            db.observe_read(&rendered.0, rows.len());
        }
        Some(
            rows.iter()
                .map(|row| {
                    let entity = T::from_row(row)?;
                    let score = B::try_get_f64(row, T::SEARCH_SCORE_COLUMN)?;
                    Ok(SearchHit { score, entity })
                })
                .collect(),
        )
    }

    async fn try_fetch_native_connection(
        &self,
        auth: Option<&DbAuthContext>,
    ) -> Option<crate::Result<SearchConnection<T>>> {
        let index = T::search_index()?;
        if let Err(error) = self.query.ensure_filter_valid() {
            return Some(Err(error));
        }
        if !index.enabled || self.query.requires_in_memory_filtering() {
            return None;
        }

        let (count_sql, count_values, row_sql, row_values) = match B::DIALECT {
            DatabaseBackend::Postgres => {
                let (count_sql, count_values) = self.render_postgres_search(index, true, false);
                let (row_sql, row_values) = self.render_postgres_search(index, false, true);
                (count_sql, count_values, row_sql, row_values)
            }
            DatabaseBackend::Sqlite => {
                let (count_sql, count_values) = self.render_sqlite_fts_search(index, true, false);
                let (row_sql, row_values) = self.render_sqlite_fts_search(index, false, true);
                (count_sql, count_values, row_sql, row_values)
            }
            DatabaseBackend::Mysql | DatabaseBackend::Mssql => return None,
        };

        let (count_rows, rows) = match B::fetch_rows_pair_with_auth(
            self.pool,
            &count_sql,
            &count_values,
            &row_sql,
            &row_values,
            auth,
        )
        .await
        {
            Ok(rows) => rows,
            Err(error) if native_search_can_fallback(index, &error) => return None,
            Err(error) => return Some(Err(error)),
        };

        let total = match count_rows.first() {
            Some(row) => match B::try_get_i64(row, "count") {
                Ok(total) => total,
                Err(error) => return Some(Err(error)),
            },
            None => 0,
        };
        let offset = self
            .pagination_config
            .resolve_page(self.query.page.as_ref(), true)
            .offset
            .max(0) as usize;
        let edges = match rows
            .iter()
            .map(|row| {
                let entity = T::from_row(row)?;
                let score = B::try_get_f64(row, T::SEARCH_SCORE_COLUMN)?;
                Ok(SearchHit { score, entity })
            })
            .collect::<crate::Result<Vec<_>>>()
        {
            Ok(hits) => hits
                .into_iter()
                .enumerate()
                .map(|(index, hit)| SearchConnectionEdge {
                    cursor: encode_cursor((offset + index) as i64),
                    score: hit.score,
                    node: hit.entity,
                })
                .collect::<Vec<_>>(),
            Err(error) => return Some(Err(error)),
        };

        Some(Ok(SearchConnection {
            page_info: PageInfo {
                has_next_page: (offset as i64 + edges.len() as i64) < total,
                has_previous_page: offset > 0,
                start_cursor: edges.first().map(|edge| edge.cursor.clone()),
                end_cursor: edges.last().map(|edge| edge.cursor.clone()),
                total_count: Some(total),
            },
            edges,
        }))
    }

    fn render_postgres_search(
        &self,
        index: &SearchIndexDef,
        count_only: bool,
        apply_default_limit: bool,
    ) -> (String, Vec<SqlValue>) {
        let mode = self.search.mode.unwrap_or_default();
        let query_text = if mode == SearchMode::Prefix {
            postgres_prefix_query(&self.search, index.min_token_len)
        } else {
            self.search.query.clone()
        };
        let function = postgres_tsquery_function(mode);
        let search_table = search_table_name(index.table_name);
        let helper_alias = self.native_search_helper_alias();
        let key_column = B::DIALECT.render_identifier(T::SEARCH_KEY_COLUMN);
        let score_column = B::DIALECT.render_identifier(T::SEARCH_SCORE_COLUMN);
        let table = B::DIALECT.render_identifier_path(T::TABLE_NAME);
        let base_columns = T::POSTGRES_SEARCH_BASE_COLUMNS;
        let use_projected_key = !base_columns.is_empty()
            && super::query::postgres_default_sort_uses_projected_columns::<T>(base_columns);
        let mut values = Vec::new();
        let (source, qualifier, document_key) = if use_projected_key {
            let alias = B::DIALECT.delimit_raw_identifier(
                &super::dialect::postgres_resolved_identifier_parts(T::TABLE_NAME)
                    .pop()
                    .unwrap_or_else(|| table.to_string()),
            );
            // Preserve the cast as an output column so the leakproof text
            // equality can drive the document B-tree under its RLS policy.
            let mut base = "SELECT ".to_owned();
            if !count_only {
                base.push_str(&base_columns.join(", "));
                base.push_str(", ");
            }
            base.push_str(&format!(
                "{} AS {key_column} FROM {table} WHERE 1 = 1",
                self.document_key_sql(),
            ));
            self.append_filter_sql(&mut base, &mut values);
            let key = format!("{alias}.{key_column}");
            (format!("({base} OFFSET 0) {alias}"), alias, key)
        } else {
            (
                table.to_string(),
                table.to_string(),
                self.document_key_sql(),
            )
        };
        let projection = if count_only {
            B::DIALECT.count_projection().to_string()
        } else {
            let columns = if use_projected_key {
                T::column_names()
            } else {
                T::search_projection()
            };
            format!("{}, {helper_alias}.{score_column}", columns.join(", "))
        };
        let lang_bind = if use_projected_key {
            B::DIALECT.placeholder(values.len() + 1)
        } else {
            "?".to_owned()
        };
        values.push(SqlValue::String(index.language.to_owned()));
        let bind = if use_projected_key {
            B::DIALECT.placeholder(values.len() + 1)
        } else {
            "?".to_owned()
        };
        values.push(SqlValue::String(query_text));
        let mut sql = format!(
            "SELECT {projection} FROM {source} \
             JOIN (SELECT entity_pk AS {key_column}, \
             CAST(ts_rank_cd(document_vector, q.query) AS DOUBLE PRECISION) AS {score_column} \
             FROM {search_table} CROSS JOIN {function}(CAST({lang_bind} AS text)::regconfig, {bind}) q(query) \
             WHERE document_vector @@ q.query) {helper_alias} \
             ON {helper_alias}.{key_column} = {document_key} WHERE 1 = 1",
        );
        if !use_projected_key {
            self.append_filter_sql(&mut sql, &mut values);
        }
        if !count_only {
            sql.push_str(&format!(" ORDER BY {helper_alias}.{score_column} DESC"));
            if !T::DEFAULT_SORT.trim().is_empty() {
                sql.push_str(", ");
                sql.push_str(T::DEFAULT_SORT);
            }
            for column in T::PRIMARY_KEYS {
                if !super::query::entity_sort_orders_by_column::<T>(
                    B::DIALECT,
                    T::DEFAULT_SORT,
                    column,
                ) {
                    let column = B::DIALECT.render_identifier_path(column);
                    sql.push_str(&format!(", {qualifier}.{column} ASC"));
                }
            }
            let page = self
                .pagination_config
                .resolve_page(self.query.page.as_ref(), apply_default_limit);
            if page.limit.is_some() || page.offset > 0 {
                sql.push_str(&B::DIALECT.render_pagination(page.limit, page.offset));
            }
        }
        (sql, values)
    }

    fn render_sqlite_fts_search(
        &self,
        index: &SearchIndexDef,
        count_only: bool,
        apply_default_limit: bool,
    ) -> (String, Vec<SqlValue>) {
        let fts_table = sqlite_fts_table_name(index.table_name);
        let helper_alias = self.native_search_helper_alias();
        let key_column = B::DIALECT.render_identifier(T::SEARCH_KEY_COLUMN);
        let score_column = B::DIALECT.render_identifier(T::SEARCH_SCORE_COLUMN);
        let projection = if count_only {
            B::DIALECT.count_projection().to_string()
        } else {
            format!(
                "{}, {helper_alias}.{score_column}",
                T::search_projection().join(", ")
            )
        };
        // A derived table also hides FTS5's implicit `rank` column from
        // entity projections, filters and relation subqueries.
        let mut sql = format!(
            "SELECT {} FROM {} \
             JOIN (SELECT entity_pk AS {key_column}, \
                   bm25({}, 1.0, 0.7, 0.4, 0.1, 0.1) * -1.0 AS {score_column} \
                   FROM {} WHERE {} MATCH ?) {helper_alias} \
             ON {helper_alias}.{key_column} = {} WHERE 1 = 1",
            projection,
            B::DIALECT.render_identifier_path(T::TABLE_NAME),
            fts_table,
            fts_table,
            fts_table,
            self.document_key_sql(),
        );
        let mut values = vec![SqlValue::String(sqlite_fts_query(
            &self.search,
            index.min_token_len,
        ))];
        self.append_filter_sql(&mut sql, &mut values);
        if !count_only {
            sql.push_str(&format!(" ORDER BY {helper_alias}.{score_column} DESC"));
            if !T::DEFAULT_SORT.trim().is_empty() {
                sql.push_str(", ");
                sql.push_str(T::DEFAULT_SORT);
            }
            for column in T::PRIMARY_KEYS {
                if !super::query::entity_sort_orders_by_column::<T>(
                    B::DIALECT,
                    T::DEFAULT_SORT,
                    column,
                ) {
                    sql.push_str(&format!(", {} ASC", self.entity_column(column)));
                }
            }
            let page = self
                .pagination_config
                .resolve_page(self.query.page.as_ref(), apply_default_limit);
            if page.limit.is_some() || page.offset > 0 {
                sql.push_str(&B::DIALECT.render_pagination(page.limit, page.offset));
            }
        }
        (sql, values)
    }

    fn native_search_helper_alias(&self) -> &'static str {
        // Keep the helper alias distinct from the entity table qualifier.
        if B::DIALECT.column_qualifier_names_table("s.__gom_search_pk", T::TABLE_NAME) {
            "__gom_search"
        } else {
            "s"
        }
    }

    fn entity_column(&self, column: &str) -> String {
        format!(
            "{}.{}",
            B::DIALECT.render_identifier_path(T::TABLE_NAME),
            B::DIALECT.render_identifier_path(column)
        )
    }

    /// The entity's primary key in the form its search document stores as
    /// `entity_pk`: a binary key as [`super::binary_key_id`] writes it
    /// (`bin:<lowercase hex>`), every other key as its text.
    fn document_key_sql(&self) -> String {
        let column = self.entity_column(T::PRIMARY_KEY);
        match (T::SEARCH_KEY_IS_BINARY, B::DIALECT) {
            (true, DatabaseBackend::Postgres) => format!("'bin:' || encode({column}, 'hex')"),
            (true, _) => format!("'bin:' || lower(hex({column}))"),
            (false, DatabaseBackend::Postgres) => format!("{column}::text"),
            (false, _) => format!("CAST({column} AS TEXT)"),
        }
    }

    fn append_filter_sql(&self, sql: &mut String, values: &mut Vec<SqlValue>) {
        // The query's checked filter: the caller's clauses, each with its
        // own values, and the attached read policies with theirs.
        match self.query.checked_filter() {
            Ok(Some(filter)) => {
                let mut next_index = values.len() + 1;
                let rendered = super::query::render_filter_expression(
                    B::DIALECT,
                    &filter,
                    &mut next_index,
                    values,
                );
                sql.push_str(" AND (");
                sql.push_str(&rendered);
                sql.push(')');
            }
            Ok(None) => {}
            // The callers refuse such a query before rendering
            // (`ensure_filter_valid`); match no row if one gets here.
            Err(_) => sql.push_str(" AND (1 = 0)"),
        }
    }

    fn slice_hits(&self, hits: Vec<SearchHit<T>>) -> Vec<SearchHit<T>> {
        let page = self
            .pagination_config
            .resolve_page(self.query.page.as_ref(), false);
        let offset = page.offset.max(0) as usize;
        let limit = page.limit.map(|limit| limit.max(0) as usize);
        if offset >= hits.len() {
            return Vec::new();
        }
        let iter = hits.into_iter().skip(offset);
        match limit {
            Some(limit) => iter.take(limit).collect(),
            None => iter.collect(),
        }
    }

    fn paginate_hits(&self, hits: Vec<SearchHit<T>>) -> SearchConnection<T> {
        let total = hits.len() as i64;
        let page = self
            .pagination_config
            .resolve_page(self.query.page.as_ref(), true);
        let offset = page.offset.max(0) as usize;
        let limit = page.limit.map(|limit| limit.max(0) as usize);
        let page_hits = if offset >= hits.len() {
            Vec::new()
        } else {
            let iter = hits.into_iter().skip(offset);
            match limit {
                Some(limit) => iter.take(limit).collect(),
                None => iter.collect(),
            }
        };
        let edges = page_hits
            .into_iter()
            .enumerate()
            .map(|(index, hit)| SearchConnectionEdge {
                cursor: encode_cursor((offset + index) as i64),
                score: hit.score,
                node: hit.entity,
            })
            .collect::<Vec<_>>();
        SearchConnection {
            page_info: PageInfo {
                has_next_page: (offset as i64 + edges.len() as i64) < total,
                has_previous_page: offset > 0,
                start_cursor: edges.first().map(|edge| edge.cursor.clone()),
                end_cursor: edges.last().map(|edge| edge.cursor.clone()),
                total_count: Some(total),
            },
            edges,
        }
    }

    /// Execute a protected generated search using finite candidate batches.
    /// Exact visible totals are returned only after exhaustion within the host
    /// AuthorizedScanConfig. Native ranking is retained; fallback ranking keeps
    /// only the requested score window while scanning bounded raw candidates.
    #[doc(hidden)]
    pub async fn fetch_authorized_connection(
        mut self,
        db: &crate::db::Database<B>,
        ctx: &async_graphql::Context<'_>,
        auth: Option<&DbAuthContext>,
        page: Option<PageInput>,
    ) -> async_graphql::Result<SearchConnection<T>>
    where
        T: super::Entity,
    {
        use super::{EntityAccessSurface, ReadVisibility};
        use crate::graphql::errors::{OrmErrorCode, OrmPublicError, graphql_error_from_sqlx};
        let invalid =
            || OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured).into_graphql_error();
        self.query
            .ensure_filter_valid()
            .map_err(graphql_error_from_sqlx)?;
        super::authorize_search_sources::<T, B>(db, super::SearchAccess::Graphql(ctx)).await?;
        let local_field_policies =
            super::read_authorization::row_dependent_local_search_source_field_policies::<T, B>(db)
                .map_err(OrmPublicError::into_graphql_error)?;
        let has_row_dependent_relations =
            super::read_authorization::has_row_dependent_search_relation_sources::<T, B>(db)
                .map_err(OrmPublicError::into_graphql_error)?;
        let requires_field_checks = !local_field_policies.is_empty() || has_row_dependent_relations;
        let visibility = db
            .read_visibility::<T>(Some(ctx), EntityAccessSurface::GraphqlQuery)
            .await
            .map_err(crate::graphql::errors::graphql_error_from_callback)?;
        self.query = self.query.with_read_visibility(&visibility)?;
        if self.query.requires_in_memory_filtering() {
            return Err(invalid());
        }
        // A client page, before either executor reads a row, the native
        // index included: the offset bound applies, and an oversized limit
        // is reduced, or refused when the host opted in.
        let resolved = db
            .client_pagination_config()
            .resolve_client_page(page.as_ref(), true)
            .map_err(|error| error.into_graphql_error())?;
        let page = Some(PageInput {
            limit: resolved.limit,
            offset: Some(resolved.offset),
        });
        self.query.page = page.clone();
        self.explicit_limit = None;
        self.builder_offset = false;
        if !requires_field_checks
            && matches!(
                visibility,
                ReadVisibility::Complete(_) | ReadVisibility::Unrestricted
            )
            && let Some(result) = self.try_fetch_native_connection(auth).await
        {
            return result.map_err(graphql_error_from_sqlx);
        }
        let field_policy_only_scan =
            !visibility.requires_residual_checks() && requires_field_checks;
        let (batch_size, max_scanned_rows): (u32, Option<u64>) =
            if let Some(config) = db.authorized_scan_config() {
                if config.batch_size == 0 || config.max_scanned_rows == 0 {
                    return Err(invalid());
                }
                (config.batch_size, Some(u64::from(config.max_scanned_rows)))
            } else if field_policy_only_scan {
                let pagination = db.pagination_config();
                let max_scanned = pagination
                    .max_scanned_rows
                    .map(|value| u64::try_from(value.max(0)).unwrap_or(0));
                let batch = pagination
                    .max_limit
                    .or(pagination.default_limit)
                    .and_then(|value| u32::try_from(value).ok())
                    .filter(|&value| value > 0)
                    .unwrap_or(100);
                (batch, max_scanned)
            } else {
                return Err(invalid());
            };
        let budget_exceeded = || {
            if field_policy_only_scan {
                OrmPublicError::new(OrmErrorCode::PageLimitExceeded).into_graphql_error()
            } else {
                invalid()
            }
        };
        let resolved = db
            .client_pagination_config()
            .resolve_client_page(page.as_ref(), true)
            .map_err(|error| error.into_graphql_error())?;
        let offset = resolved.offset.max(0) as usize;
        let limit = resolved.limit.ok_or_else(invalid)?.max(0) as usize;
        let window = match max_scanned_rows {
            Some(cap) => offset
                .saturating_add(limit)
                .min(usize::try_from(cap).unwrap_or(usize::MAX)),
            None => offset.saturating_add(limit),
        };
        self.pagination_config = PaginationConfig::unbounded().into();
        let mut native = None;
        let mut scanned = 0_u64;
        let mut total = 0_i64;
        let mut retained: Vec<SearchHit<T>> = Vec::new();
        loop {
            let (size, look_ahead) = match max_scanned_rows {
                Some(cap) => {
                    let remaining = cap.saturating_sub(scanned);
                    if remaining == 0 {
                        if field_policy_only_scan {
                            (1_u32, true)
                        } else {
                            return Err(invalid());
                        }
                    } else {
                        let step = u64::from(batch_size).min(remaining);
                        (u32::try_from(step).unwrap_or(batch_size), false)
                    }
                }
                None => (batch_size, false),
            };
            let offset_i64 = i64::try_from(scanned).map_err(|_| budget_exceeded())?;
            let candidate_page = PageInput {
                limit: Some(i64::from(size)),
                offset: Some(offset_i64),
            };
            self.query.page = Some(candidate_page.clone());
            let (hits, fetched) = if native != Some(false) {
                match self.try_fetch_native_observed(auth, Some(db)).await {
                    Some(result) => {
                        native = Some(true);
                        let hits = result.map_err(graphql_error_from_sqlx)?;
                        let fetched = hits.len();
                        (hits, fetched)
                    }
                    None if native == Some(true) || db.authorized_scan_config().is_none() => {
                        return Err(invalid());
                    }
                    None => {
                        native = Some(false);
                        let rows = self
                            .query
                            .clone()
                            .paginate(&candidate_page)
                            .fetch_all_with_auth_and_pagination(
                                db,
                                auth,
                                PaginationConfig::unbounded(),
                            )
                            .await
                            .map_err(graphql_error_from_sqlx)?;
                        let fetched = rows.len();
                        (self.score_entities(rows), fetched)
                    }
                }
            } else {
                let rows = self
                    .query
                    .clone()
                    .paginate(&candidate_page)
                    .fetch_all_with_auth_and_pagination(db, auth, PaginationConfig::unbounded())
                    .await
                    .map_err(graphql_error_from_sqlx)?;
                let fetched = rows.len();
                (self.score_entities(rows), fetched)
            };
            if look_ahead {
                if fetched == 0 {
                    break;
                }
                return Err(budget_exceeded());
            }
            scanned = scanned.saturating_add(u64::try_from(fetched).unwrap_or(u64::MAX));
            let mut batch_candidates = Vec::with_capacity(hits.len());
            for hit in hits {
                if visibility.requires_residual_checks()
                    && !db
                        .can_read_row(
                            Some(ctx),
                            T::entity_name(),
                            T::metadata().read_policy,
                            EntityAccessSurface::GraphqlQuery,
                            &hit.entity,
                        )
                        .await
                        .map_err(crate::graphql::loaders::relation_authorization_error)?
                {
                    continue;
                }
                if !local_field_policies.is_empty()
                    && !super::read_authorization::authorize_hit_search_sources::<T, B>(
                        db,
                        ctx,
                        &local_field_policies,
                        &hit.entity,
                    )
                    .await?
                {
                    continue;
                }
                batch_candidates.push(hit);
            }
            if has_row_dependent_relations && !batch_candidates.is_empty() {
                let hit_refs = batch_candidates
                    .iter()
                    .map(|hit| &hit.entity)
                    .collect::<Vec<_>>();
                let allowed =
                    T::authorize_search_relation_hits(&hit_refs, db, Some(ctx), auth).await?;
                if allowed.len() != batch_candidates.len() {
                    return Err(crate::graphql::errors::OrmPublicError::new(
                        crate::graphql::errors::OrmErrorCode::AuthorizationMisconfigured,
                    )
                    .with_internal("search_relation hit authorization returned mismatched length")
                    .into_graphql_error());
                }
                batch_candidates = batch_candidates
                    .into_iter()
                    .zip(allowed)
                    .filter_map(|(hit, ok)| ok.then_some(hit))
                    .collect();
            }
            for hit in batch_candidates {
                if native == Some(true) {
                    if total >= offset as i64 && retained.len() < limit {
                        retained.push(hit);
                    }
                } else if window > 0 {
                    // Preserve stable candidate order for tied fallback scores.
                    let position = retained.partition_point(|item| item.score >= hit.score);
                    if position < window {
                        retained.insert(position, hit);
                        if retained.len() > window {
                            retained.pop();
                        }
                    }
                }
                total += 1;
            }
            if fetched < size as usize {
                break;
            }
        }
        let hits = if native == Some(true) {
            retained
        } else {
            retained.into_iter().skip(offset).take(limit).collect()
        };
        let edges = hits
            .into_iter()
            .enumerate()
            .map(|(index, hit)| SearchConnectionEdge {
                cursor: encode_cursor((offset + index) as i64),
                score: hit.score,
                node: hit.entity,
            })
            .collect::<Vec<_>>();
        Ok(SearchConnection {
            page_info: PageInfo {
                has_next_page: (offset as i64).saturating_add(edges.len() as i64) < total,
                has_previous_page: offset > 0,
                start_cursor: edges.first().map(|edge| edge.cursor.clone()),
                end_cursor: edges.last().map(|edge| edge.cursor.clone()),
                total_count: Some(total),
            },
            edges,
        })
    }

    /// Execute the search and return matching hits.
    ///
    /// Native Postgres and SQLite FTS5 strategies apply any configured
    /// `limit`/`offset` in SQL. Fallback scoring loads candidates, scores them
    /// in Rust, and then slices the requested page.
    pub async fn fetch_all(self) -> crate::Result<Vec<SearchHit<T>>> {
        self.check_explicit_limit()?;
        if let Some(result) = self.try_fetch_native(None).await {
            return result;
        }
        let mut query = self.query.clone();
        query.page = None;
        let entities = query.fetch_all(&PoolRef { pool: self.pool }).await?;
        Ok(self.slice_hits(self.score_entities(entities)))
    }

    /// Execute the search with an optional database auth context.
    ///
    /// PostgreSQL keeps native search enabled when `auth` is present by running
    /// the search SQL inside the same transaction-local auth context used by
    /// generated resolvers.
    pub async fn fetch_all_with_auth(
        self,
        auth: Option<&DbAuthContext>,
    ) -> crate::Result<Vec<SearchHit<T>>> {
        self.check_explicit_limit()?;
        if let Some(result) = self.try_fetch_native(auth).await {
            return result;
        }
        let mut query = self.query.clone();
        query.page = None;
        let entities = query
            .fetch_all_with_auth(&PoolRef { pool: self.pool }, auth)
            .await?;
        Ok(self.slice_hits(self.score_entities(entities)))
    }

    /// [`Self::fetch_all_with_auth`], also reporting how many candidate rows
    /// the search read: the native hits, or every fallback candidate.
    async fn fetch_all_with_auth_counted(
        &self,
        auth: Option<&DbAuthContext>,
    ) -> crate::Result<(Vec<SearchHit<T>>, usize)> {
        self.check_explicit_limit()?;
        if let Some(result) = self.try_fetch_native(auth).await {
            let hits = result?;
            let read = hits.len();
            return Ok((hits, read));
        }
        // The same candidate read as the fallback path above, counted.
        let candidates = self
            .query
            .fetch_candidates_with_auth(&PoolRef { pool: self.pool }, auth, 0, None)
            .await?;
        let read = candidates.len();
        let entities = candidates
            .into_iter()
            .filter_map(|(entity, matches)| matches.then_some(entity))
            .collect();
        Ok((self.slice_hits(self.score_entities(entities)), read))
    }

    /// Execute the search and return a GraphQL-style connection.
    ///
    /// Native strategies run a count query and a page query through the backend
    /// pair-fetch API. Fallback strategies score once, count the scored hits,
    /// and slice the requested page in memory.
    pub async fn fetch_connection(self) -> crate::Result<SearchConnection<T>> {
        self.check_explicit_limit()?;
        if let Some(result) = self.try_fetch_native_connection(None).await {
            return result;
        }
        let mut query = self.query.clone();
        query.page = None;
        let entities = query.fetch_all(&PoolRef { pool: self.pool }).await?;
        let hits = self.score_entities(entities);
        Ok(self.paginate_hits(hits))
    }

    /// Execute the search with auth and return a GraphQL-style connection.
    ///
    /// PostgreSQL database auth context and RLS settings are applied to both
    /// the count query and row query.
    pub async fn fetch_connection_with_auth(
        self,
        auth: Option<&DbAuthContext>,
    ) -> crate::Result<SearchConnection<T>> {
        self.check_explicit_limit()?;
        if let Some(result) = self.try_fetch_native_connection(auth).await {
            return result;
        }
        let mut query = self.query.clone();
        query.page = None;
        let entities = query
            .fetch_all_with_auth(&PoolRef { pool: self.pool }, auth)
            .await?;
        let hits = self.score_entities(entities);
        Ok(self.paginate_hits(hits))
    }
}

struct PoolRef<'a, B: OrmBackend> {
    pool: &'a B::Pool,
}

impl<B: OrmBackend> PoolProvider<B> for PoolRef<'_, B> {
    fn pool(&self) -> &B::Pool {
        self.pool
    }
}

/// Upsert a generated search document inside an existing write transaction.
pub async fn upsert_search_document_on<B>(
    context: &mut super::MutationContext<'_, B>,
    index: &SearchIndexDef,
    document: &SearchDocument,
) -> crate::Result<()>
where
    B: WriteBackend,
{
    upsert_search_document_for_table_on(context, index.table_name, index.language, document).await
}

/// Upsert the search document of one row of `table_name`, whose search index
/// uses the PostgreSQL text search configuration `language`.
pub(crate) async fn upsert_search_document_for_table_on<B>(
    context: &mut super::MutationContext<'_, B>,
    table_name: &str,
    language: &str,
    document: &SearchDocument,
) -> crate::Result<()>
where
    B: WriteBackend,
{
    match B::DIALECT {
        DatabaseBackend::Postgres => {
            upsert_postgres_search_document_on::<B>(context, table_name, language, document).await
        }
        DatabaseBackend::Sqlite => {
            upsert_sqlite_search_document_on::<B>(context, table_name, document).await
        }
        DatabaseBackend::Mysql | DatabaseBackend::Mssql => Err(sqlx::Error::Protocol(format!(
            "full-text search execution is not implemented for {}",
            B::DIALECT.name()
        ))),
    }
}

async fn upsert_postgres_search_document_on<B>(
    context: &mut super::MutationContext<'_, B>,
    table_name: &str,
    language: &str,
    document: &SearchDocument,
) -> crate::Result<()>
where
    B: WriteBackend,
{
    let table = search_table_name(table_name);
    let sql = format!(
        "INSERT INTO {table} \
         (entity_pk, entity_pk_json, document_text, document_vector, updated_at) \
         VALUES (?, ?::jsonb, ?, \
         setweight(to_tsvector(CAST(? AS text)::regconfig, ?), 'A') || \
         setweight(to_tsvector(CAST(? AS text)::regconfig, ?), 'B') || \
         setweight(to_tsvector(CAST(? AS text)::regconfig, ?), 'C') || \
         setweight(to_tsvector(CAST(? AS text)::regconfig, ?), 'D'), ?) \
         ON CONFLICT (entity_pk) DO UPDATE SET \
         entity_pk_json = EXCLUDED.entity_pk_json, \
         document_text = EXCLUDED.document_text, \
         document_vector = EXCLUDED.document_vector, \
         updated_at = EXCLUDED.updated_at",
    );
    let values = vec![
        SqlValue::String(document.entity_pk.clone()),
        SqlValue::Json(document.entity_pk_json.clone()),
        SqlValue::String(document.document_text()),
        SqlValue::String(language.to_owned()),
        SqlValue::String(document.text_for_weight(SearchWeight::A)),
        SqlValue::String(language.to_owned()),
        SqlValue::String(document.text_for_weight(SearchWeight::B)),
        SqlValue::String(language.to_owned()),
        SqlValue::String(document.text_for_weight(SearchWeight::C)),
        SqlValue::String(language.to_owned()),
        SqlValue::String(document.text_for_weight(SearchWeight::D)),
        SqlValue::Int(current_epoch_seconds()),
    ];
    context.execute(&sql, &values).await?;
    Ok(())
}

async fn upsert_sqlite_search_document_on<B>(
    context: &mut super::MutationContext<'_, B>,
    table_name: &str,
    document: &SearchDocument,
) -> crate::Result<()>
where
    B: WriteBackend,
{
    let table = sqlite_fts_table_name(table_name);
    let delete_sql = format!("DELETE FROM {table} WHERE entity_pk = ?");
    context
        .execute(&delete_sql, &[SqlValue::String(document.entity_pk.clone())])
        .await?;
    let insert_sql = format!(
        "INSERT INTO {table} \
         (entity_pk, weight_a, weight_b, weight_c, weight_d, document_text) \
         VALUES (?, ?, ?, ?, ?, ?)"
    );
    let values = vec![
        SqlValue::String(document.entity_pk.clone()),
        SqlValue::String(document.text_for_weight(SearchWeight::A)),
        SqlValue::String(document.text_for_weight(SearchWeight::B)),
        SqlValue::String(document.text_for_weight(SearchWeight::C)),
        SqlValue::String(document.text_for_weight(SearchWeight::D)),
        SqlValue::String(document.document_text()),
    ];
    context.execute(&insert_sql, &values).await?;
    Ok(())
}

/// Delete a generated search document inside an existing write transaction.
pub async fn delete_search_document_on<B>(
    context: &mut super::MutationContext<'_, B>,
    index: &SearchIndexDef,
    entity_pk: &str,
) -> crate::Result<()>
where
    B: WriteBackend,
{
    delete_search_document_for_table_on(context, index.table_name, entity_pk).await
}

/// Delete the search document of one row of `table_name`.
pub(crate) async fn delete_search_document_for_table_on<B>(
    context: &mut super::MutationContext<'_, B>,
    table_name: &str,
    entity_pk: &str,
) -> crate::Result<()>
where
    B: WriteBackend,
{
    let table = match B::DIALECT {
        DatabaseBackend::Postgres => search_table_name(table_name),
        DatabaseBackend::Sqlite => sqlite_fts_table_name(table_name),
        DatabaseBackend::Mysql | DatabaseBackend::Mssql => {
            return Err(sqlx::Error::Protocol(format!(
                "full-text search execution is not implemented for {}",
                B::DIALECT.name()
            )));
        }
    };
    let sql = format!("DELETE FROM {table} WHERE entity_pk = ?");
    context
        .execute(&sql, &[SqlValue::String(entity_pk.to_string())])
        .await?;
    Ok(())
}

fn current_epoch_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(all(test, feature = "postgres"))]
mod postgres_tests {
    use super::*;
    use crate::graphql::orm::PostgresBackend;

    #[derive(Clone, Debug, serde::Serialize, serde::Deserialize, crate::GraphQLEntity)]
    #[graphql_entity(backend = "postgres", table = "public.indexed_records", auth = "none")]
    #[graphql_rls(select(tenant = "tenant"))]
    #[graphql_orm(search(index = true))]
    struct IndexedRecord {
        #[primary_key]
        #[sortable]
        id: i64,
        tenant: String,
        #[graphql_orm(searchable(weight = "A"))]
        title: String,
    }

    #[tokio::test]
    async fn native_search_rows_and_counts_probe_documents_from_rls_base_rows() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/unused")
            .unwrap();
        let query = EntitySearchQuery::<IndexedRecord, (), PostgresBackend>::new(
            &pool,
            SearchInput {
                query: "needle".into(),
                mode: None,
                min_score: None,
            },
        );
        for count_only in [false, true] {
            let (sql, _) = query.render_postgres_search(
                IndexedRecord::search_index().unwrap(),
                count_only,
                true,
            );
            assert!(!sql.contains("JOIN LATERAL"), "{sql}");
            assert!(
                sql.contains(
                    "public.indexed_records.id::text AS __gom_search_pk FROM public.indexed_records"
                ) && sql.contains(r#"OFFSET 0) "indexed_records" JOIN"#),
                "{sql}"
            );
        }
    }
    #[tokio::test]
    #[ignore = "requires test-owned PostgreSQL container"]
    async fn postgres_rls_search_planner_chooses_the_join() -> Result<(), Box<dyn std::error::Error>>
    {
        use crate::graphql::orm::migrations::owned_postgres_support::OwnedPostgres;

        let pool = OwnedPostgres::pool("rls-search-plan", 1).await?;
        // The limit only stops a hang: loading 200,000 rows and their GIN-indexed
        // documents can take far longer on a busy runner than on an idle one.
        sqlx::raw_sql(
            "SET statement_timeout = '5min';
             CREATE ROLE tenant_reader NOSUPERUSER NOBYPASSRLS;
             CREATE ROLE full_reader NOSUPERUSER NOBYPASSRLS;
             CREATE TABLE indexed_records (id bigint PRIMARY KEY, tenant text, title text);
             CREATE TABLE __graphql_orm_search_public_indexed_records (
                 entity_pk text PRIMARY KEY, document_vector tsvector NOT NULL
             );
             CREATE INDEX ON __graphql_orm_search_public_indexed_records USING gin (document_vector);
             INSERT INTO indexed_records
                 SELECT id, 'tenant-' || (id % 10),
                     CASE WHEN id % 1000 = 0 THEN 'needle hay report' ELSE 'hay stack report' END
                 FROM generate_series(1, 200000) id;
             INSERT INTO __graphql_orm_search_public_indexed_records
                 SELECT id::text, to_tsvector('english', title) FROM indexed_records;
             ANALYZE indexed_records;
             ANALYZE __graphql_orm_search_public_indexed_records;
             ALTER TABLE indexed_records ENABLE ROW LEVEL SECURITY;
             ALTER TABLE indexed_records FORCE ROW LEVEL SECURITY;
             ALTER TABLE __graphql_orm_search_public_indexed_records ENABLE ROW LEVEL SECURITY;
             ALTER TABLE __graphql_orm_search_public_indexed_records FORCE ROW LEVEL SECURITY;
             CREATE POLICY tenant_only ON indexed_records FOR SELECT
                 USING (tenant = current_setting('app.tenant_id', true));
             CREATE POLICY all_rows ON indexed_records FOR SELECT TO full_reader USING (true);
             CREATE POLICY document_visible ON __graphql_orm_search_public_indexed_records FOR SELECT
                 USING (EXISTS (SELECT 1 FROM indexed_records base
                     WHERE base.id = __graphql_orm_search_public_indexed_records.entity_pk::bigint));
             GRANT SELECT ON indexed_records, __graphql_orm_search_public_indexed_records
                 TO tenant_reader, full_reader;",
        )
        .execute(&pool)
        .await?;

        for (role, term, expect_probe) in [
            ("tenant_reader", "needle", true),
            ("full_reader", "needle", false),
            ("full_reader", "hay", false),
        ] {
            let mut tx = pool.begin().await?;
            sqlx::raw_sql(&format!(
                "SET LOCAL ROLE {role};
                 SET LOCAL app.tenant_id = 'tenant-0';"
            ))
            .execute(&mut *tx)
            .await?;
            let query = EntitySearchQuery::<IndexedRecord, (), PostgresBackend>::new(
                &pool,
                SearchInput {
                    query: term.into(),
                    mode: None,
                    min_score: None,
                },
            )
            .limit(20);
            for count_only in [false, true] {
                let (sql, values) = query.render_postgres_search(
                    IndexedRecord::search_index().unwrap(),
                    count_only,
                    true,
                );
                let explain_sql = format!("EXPLAIN (COSTS OFF) {sql}");
                let mut explain = sqlx::query_scalar(&explain_sql);
                for value in values {
                    let SqlValue::String(text) = value else {
                        panic!("expected string search parameter");
                    };
                    explain = explain.bind(text);
                }
                let plan: Vec<String> = explain.fetch_all(&mut *tx).await?;
                let plan = plan.join("\n");
                assert_eq!(
                    plan.contains("Index Cond: (entity_pk ="),
                    expect_probe,
                    "{role}, count_only={count_only}:\n{plan}",
                );
                if !expect_probe {
                    assert!(
                        plan.contains("Hash Join") || plan.contains("Merge Join"),
                        "{plan}"
                    );
                }
            }
            tx.rollback().await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn postgres_search_binds_language_as_parameter() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/unused")
            .unwrap();
        let query = EntitySearchQuery::<IndexedRecord, (), PostgresBackend>::new(
            &pool,
            SearchInput {
                query: "needle".into(),
                mode: None,
                min_score: None,
            },
        );
        let mut index = *IndexedRecord::search_index().unwrap();
        let invalid_language = "not a configuration";
        index.language = invalid_language;
        for count_only in [false, true] {
            let (sql, values) = query.render_postgres_search(&index, count_only, true);
            assert!(
                !sql.contains(invalid_language),
                "language must be bound as a parameter, not interpolated into SQL: {sql}"
            );
            assert!(sql.contains("regconfig"), "{sql}");
            assert!(
                values.iter().any(
                    |value| matches!(value, SqlValue::String(text) if text == invalid_language)
                ),
                "language must appear in bound parameter values: {values:?}"
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires test-owned PostgreSQL container"]
    async fn postgres_search_upsert_binds_language_as_parameter()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::graphql::orm::migrations::owned_postgres_support::OwnedPostgres;
        use crate::graphql::orm::{MutationContext, SearchIndexStrategy};

        let pool = OwnedPostgres::pool("search-lang-bind", 1).await?;
        let table = search_table_name("public.lang_bind_records");
        sqlx::raw_sql(&format!(
            "SET statement_timeout = '10s';
             CREATE TABLE {table} (
                 entity_pk TEXT PRIMARY KEY,
                 entity_pk_json JSONB NOT NULL,
                 document_text TEXT NOT NULL,
                 document_vector TSVECTOR NOT NULL,
                 updated_at BIGINT NOT NULL
             );"
        ))
        .execute(&pool)
        .await?;

        let valid_index = SearchIndexDef {
            entity_name: "LangBindRecord",
            table_name: "public.lang_bind_records",
            primary_key: "id",
            index_name: "__graphql_orm_search_public_lang_bind_records_idx",
            strategy: SearchIndexStrategy::PostgresTsvector,
            enabled: true,
            language: "english",
            tokenizer: "unicode61",
            min_token_len: 2,
            fallback_enabled: false,
            fields: &[],
            json_paths: &[],
            relations: &[],
        };
        let document = SearchDocument {
            entity_pk: "doc-1".into(),
            entity_pk_json: serde_json::json!("doc-1"),
            chunks: vec![SearchDocumentChunk {
                source: SearchDocumentSource::Field {
                    field_name: "title",
                },
                weight: SearchWeight::A,
                text: "search binding works".into(),
            }],
        };

        let db = crate::db::Database::<PostgresBackend>::new(pool.clone());
        let tx = pool.begin().await?;
        let mut ctx = MutationContext::<PostgresBackend>::new(&db, tx);
        upsert_search_document_on(&mut ctx, &valid_index, &document).await?;
        ctx.commit_and_emit().await?;

        let invalid_index = SearchIndexDef {
            language: "not'a configuration",
            ..valid_index
        };
        let invalid_doc = SearchDocument {
            entity_pk: "doc-2".into(),
            entity_pk_json: serde_json::json!("doc-2"),
            ..document
        };
        let tx = pool.begin().await?;
        let mut ctx = MutationContext::<PostgresBackend>::new(&db, tx);
        let result = upsert_search_document_on(&mut ctx, &invalid_index, &invalid_doc).await;
        let _ = ctx.rollback().await;
        let error = result.expect_err("invalid search language must be rejected as a parameter");
        let message = error.to_string();
        assert!(
            message.contains("invalid name syntax")
                || (message.contains("text search configuration")
                    && message.contains("does not exist")),
            "expected regconfig parameter error, got: {message}"
        );
        let count: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
            .fetch_one(&pool)
            .await?;
        assert_eq!(count, 1, "invalid language upsert must not insert a row");
        Ok(())
    }
}
