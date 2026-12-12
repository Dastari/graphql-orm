use super::super::OrmBackend;
use super::entity_query::EntityQuery;
use super::traits::{Entity, FromSqlRow};

/// Defaults and bounds for connection pages, visible-row scans, and generated bulk writes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PaginationConfig {
    /// Limit applied to connection-style queries when the request omits a limit.
    pub default_limit: Option<i64>,
    /// Maximum accepted explicit or default limit.
    pub max_limit: Option<i64>,
    /// Maximum candidate rows one visible-row scan of a Rust repository read
    /// takes from the database, plus one look-ahead row. A read scans when its
    /// row checks run in Rust (a row policy whose Repository-surface decision
    /// is `CallbackOnly` or `Prefilter`, or `Complete` for repository search),
    /// or rescans when the row callback refuses a row of a page its decision
    /// should have served. `limit` and `offset` then count visible rows, and a
    /// scan that would need more candidates fails with `PAGE_LIMIT_EXCEEDED`
    /// rather than return a short page. It does not bound or refuse a read
    /// that needs no scan. Whether the budget runs out depends on
    /// rows the caller cannot see, so set it in trusted code. The same budget
    /// caps the candidates a generated GraphQL bulk write classifies when its
    /// row policy or filter is evaluated in Rust. `None` removes the bound.
    pub max_scanned_rows: Option<i64>,
    /// Maximum rows one generated GraphQL `updateMany` or `deleteMany` field
    /// may write. A bulk write that matches more rows the caller is allowed
    /// to write is refused with `PAGE_LIMIT_EXCEEDED` before any row changes;
    /// it is never truncated. The bound counts rows after visibility: rows
    /// the caller can neither read nor write are not counted, so for a fixed
    /// set of rows the caller may write the outcome does not depend on other
    /// matching rows. When row policy or a filter is evaluated in Rust, the
    /// candidates are classified in bounded pages and the scan is capped by
    /// [`Self::max_scanned_rows`], as for reads. The bound applies to each
    /// bulk mutation field of a request separately. Repository `update_where`
    /// and `delete_where` helpers are trusted code and are not bounded by it.
    /// `None` removes the bound.
    pub max_bulk_write_rows: Option<i64>,
}

impl Default for PaginationConfig {
    fn default() -> Self {
        Self {
            default_limit: Some(Self::DEFAULT_LIMIT),
            max_limit: Some(Self::DEFAULT_MAX_LIMIT),
            max_scanned_rows: Some(Self::DEFAULT_MAX_SCANNED_ROWS),
            max_bulk_write_rows: Some(Self::DEFAULT_MAX_BULK_WRITE_ROWS),
        }
    }
}

impl PaginationConfig {
    /// Build a client policy without changing the configuration's public fields.
    pub fn into_client_policy(self, refuse: bool) -> ClientPaginationConfig {
        ClientPaginationConfig::from(self).with_oversized_limit_refusal(refuse)
    }

    /// Secure recommended default connection limit.
    pub const SECURE_DEFAULT_LIMIT: i64 = 50;
    /// Secure recommended maximum connection limit.
    pub const SECURE_MAX_LIMIT: i64 = 100;
    /// Legacy default connection limit retained for migration.
    pub const LEGACY_DEFAULT_LIMIT: i64 = 1000;
    /// Legacy maximum connection limit retained for migration.
    pub const LEGACY_MAX_LIMIT: i64 = 1000;

    /// Default connection limit used when a request omits `PageInput.limit`.
    ///
    /// **Current default:** [`Self::SECURE_DEFAULT_LIMIT`] (`50`).
    /// **Previous default:** [`Self::LEGACY_DEFAULT_LIMIT`] (`1000`).
    /// **Secure recommended:** [`Self::SECURE_DEFAULT_LIMIT`].
    /// Use [`Self::legacy`] to restore the previous behavior during migration.
    pub const DEFAULT_LIMIT: i64 = Self::SECURE_DEFAULT_LIMIT;
    /// Default cap applied to explicit and default limits.
    ///
    /// **Current default:** [`Self::SECURE_MAX_LIMIT`] (`100`).
    /// **Previous default:** [`Self::LEGACY_MAX_LIMIT`] (`1000`).
    pub const DEFAULT_MAX_LIMIT: i64 = Self::SECURE_MAX_LIMIT;
    /// Default row scan budget of a Rust repository read whose row checks run
    /// in Rust; see [`Self::max_scanned_rows`].
    pub const DEFAULT_MAX_SCANNED_ROWS: i64 = 10_000;
    /// Default row bound of a generated GraphQL bulk write; see
    /// [`Self::max_bulk_write_rows`].
    pub const DEFAULT_MAX_BULK_WRITE_ROWS: i64 = 10_000;
    /// Recommended maximum client page offset, for
    /// `DatabaseBuilder::max_page_offset`, and the value of
    /// [`Self::DEFAULT_MAX_OFFSET`].
    ///
    /// Every backend reads and discards the rows an offset skips, so a large
    /// one costs a scan of that many rows per request; page deeper with
    /// keyset cursors. A client offset above a configured maximum is refused
    /// with `PAGE_LIMIT_EXCEEDED`.
    pub const RECOMMENDED_MAX_OFFSET: i64 = 10_000;
    /// Default maximum client page offset of a `Database`
    /// (`DatabaseBuilder::max_page_offset`): [`Self::RECOMMENDED_MAX_OFFSET`].
    ///
    /// `DatabaseBuilder::max_page_offset(None)` or
    /// `Database::with_max_page_offset(None)` is the explicit opt-out that
    /// leaves client offsets unbounded. A [`ClientPaginationConfig`] built
    /// directly from a `PaginationConfig`, and so a pool or transaction
    /// without a `Database`, has no offset maximum unless
    /// [`ClientPaginationConfig::with_max_offset`] sets one.
    pub const DEFAULT_MAX_OFFSET: Option<i64> = Some(Self::RECOMMENDED_MAX_OFFSET);

    /// Create a config that does not add a default limit and does not cap limits.
    ///
    /// Use only for trusted internal jobs. GraphQL surfaces should keep bounds.
    pub const fn unbounded() -> Self {
        Self {
            default_limit: None,
            max_limit: None,
            max_scanned_rows: None,
            max_bulk_write_rows: None,
        }
    }

    /// Restore the pre-0.3 connection limits (`1000` / `1000`).
    pub const fn legacy() -> Self {
        Self {
            default_limit: Some(Self::LEGACY_DEFAULT_LIMIT),
            max_limit: Some(Self::LEGACY_MAX_LIMIT),
            max_scanned_rows: Some(Self::DEFAULT_MAX_SCANNED_ROWS),
            max_bulk_write_rows: Some(Self::DEFAULT_MAX_BULK_WRITE_ROWS),
        }
    }

    /// Secure recommended limits (`50` / `100`).
    pub const fn secure() -> Self {
        Self {
            default_limit: Some(Self::SECURE_DEFAULT_LIMIT),
            max_limit: Some(Self::SECURE_MAX_LIMIT),
            max_scanned_rows: Some(Self::DEFAULT_MAX_SCANNED_ROWS),
            max_bulk_write_rows: Some(Self::DEFAULT_MAX_BULK_WRITE_ROWS),
        }
    }

    /// Create a config with the default limit disabled but explicit limits capped.
    pub const fn explicit_only(max_limit: i64) -> Self {
        Self {
            default_limit: None,
            max_limit: Some(max_limit),
            max_scanned_rows: Some(Self::DEFAULT_MAX_SCANNED_ROWS),
            max_bulk_write_rows: Some(Self::DEFAULT_MAX_BULK_WRITE_ROWS),
        }
    }

    /// Return a copy with a different default limit.
    pub fn with_default_limit(mut self, default_limit: Option<i64>) -> Self {
        self.default_limit = default_limit;
        self
    }

    /// Return a copy with a different maximum limit.
    pub fn with_max_limit(mut self, max_limit: Option<i64>) -> Self {
        self.max_limit = max_limit;
        self
    }

    /// Return a copy with a different row scan budget; see
    /// [`Self::max_scanned_rows`].
    pub fn with_max_scanned_rows(mut self, max_scanned_rows: Option<i64>) -> Self {
        self.max_scanned_rows = max_scanned_rows;
        self
    }

    /// Return a copy with a different generated bulk-write row bound; see
    /// [`Self::max_bulk_write_rows`].
    pub fn with_max_bulk_write_rows(mut self, max_bulk_write_rows: Option<i64>) -> Self {
        self.max_bulk_write_rows = max_bulk_write_rows;
        self
    }

    /// Clamp one explicit limit without applying a default.
    ///
    /// This is GraphQL page semantics: an oversized client `page.limit` is
    /// reduced to `max_limit`, and the connection's `pageInfo` reports the
    /// remaining rows. Trusted Rust code that needs an exact bound, such as a
    /// `bound + 1` overflow check, should use [`Self::checked_explicit_limit`]
    /// instead, which refuses rather than reduces.
    pub fn clamp_explicit_limit(&self, limit: Option<i64>) -> Option<i64> {
        limit.map(|limit| self.clamp_limit_value(limit))
    }

    /// Check one trusted explicit row limit against `max_limit` without
    /// changing it.
    ///
    /// The Rust repository builders' `limit(n)` uses this, so a limit is
    /// honoured exactly or refused, never silently reduced. Raise the maximum
    /// with [`Database::with_pagination_config`](crate::db::Database::with_pagination_config)
    /// or `DatabaseBuilder::max_page_limit` when trusted code needs a larger
    /// bound.
    ///
    /// # Errors
    ///
    /// Returns [`OrmErrorCode::PageLimitExceeded`](crate::graphql::errors::OrmErrorCode::PageLimitExceeded)
    /// when `limit` exceeds `max_limit`, and
    /// [`OrmErrorCode::InvalidInput`](crate::graphql::errors::OrmErrorCode::InvalidInput)
    /// when `limit` is negative.
    pub fn checked_explicit_limit(
        &self,
        limit: i64,
    ) -> Result<i64, crate::graphql::errors::OrmPublicError> {
        use crate::graphql::errors::{OrmErrorCode, OrmPublicError};
        if limit < 0 {
            return Err(OrmPublicError::with_message(
                OrmErrorCode::InvalidInput,
                "requested limit must not be negative",
            ));
        }
        match self.max_limit {
            Some(maximum) if limit > maximum.max(0) => Err(OrmPublicError::with_message(
                OrmErrorCode::PageLimitExceeded,
                format!(
                    "requested limit {limit} exceeds the configured maximum page limit {}",
                    maximum.max(0)
                ),
            )),
            _ => Ok(limit),
        }
    }

    /// Apply a per-read maximum set with a builder's `with_max_limit`.
    pub(crate) fn with_read_maximum(mut self, maximum: Option<i64>) -> Self {
        if let Some(maximum) = maximum {
            self.max_limit = Some(maximum);
        }
        self
    }

    /// Apply a per-read scan budget set with a builder's `with_max_scanned_rows`.
    pub(crate) fn with_read_scan_budget(mut self, budget: Option<i64>) -> Self {
        if let Some(budget) = budget {
            self.max_scanned_rows = Some(budget);
        }
        self
    }

    /// Resolve the row bound of one Rust repository read.
    ///
    /// An explicit limit is checked by [`Self::checked_explicit_limit`]. An
    /// omitted limit reads at most `max_limit` rows and fails closed when more
    /// rows match, so an omitted limit never truncates either.
    pub(crate) fn repository_bound(&self, limit: Option<i64>) -> crate::Result<RepositoryBound> {
        match limit {
            Some(limit) => self
                .checked_explicit_limit(limit)
                .map(RepositoryBound::Exact)
                .map_err(crate::graphql::errors::sqlx_error_from_public),
            None => Ok(match self.max_limit {
                Some(maximum) => RepositoryBound::FailClosed(maximum.max(0)),
                None => RepositoryBound::Unbounded,
            }),
        }
    }

    /// Resolve a scan bound that never refuses an overflow: an explicit limit
    /// is checked, an omitted one reads up to `max_limit` rows.
    pub(crate) fn repository_scan_bound(
        &self,
        limit: Option<i64>,
    ) -> crate::Result<RepositoryBound> {
        Ok(match self.repository_bound(limit)? {
            RepositoryBound::FailClosed(maximum) => RepositoryBound::Exact(maximum),
            bound => bound,
        })
    }

    /// Resolve an optional page input into an offset/limit pair.
    ///
    /// When `apply_default_limit` is true, `default_limit` is used if the page
    /// input or its `limit` field is absent. Repository-style `fetch_all` paths
    /// pass false so callers can intentionally fetch all rows.
    pub fn resolve_page(
        &self,
        page: Option<&PageInput>,
        apply_default_limit: bool,
    ) -> PaginationRequest {
        let offset = page.map(PageInput::offset).unwrap_or(0);
        let requested_limit = page.and_then(|page| page.limit);
        let limit = if requested_limit.is_some() {
            self.clamp_explicit_limit(requested_limit)
        } else if apply_default_limit {
            self.clamp_explicit_limit(self.default_limit)
        } else {
            None
        };
        PaginationRequest { limit, offset }
    }

    fn clamp_limit_value(&self, limit: i64) -> i64 {
        let normalized = limit.max(0);
        match self.max_limit {
            Some(max_limit) => normalized.min(max_limit.max(0)),
            None => normalized,
        }
    }
}

/// Client pagination policy, separate from the source-compatible limit configuration.
#[derive(Clone, Copy, Debug)]
pub struct ClientPaginationConfig {
    config: PaginationConfig,
    refuse_oversized_limit: bool,
    max_offset: Option<i64>,
}
impl From<PaginationConfig> for ClientPaginationConfig {
    fn from(config: PaginationConfig) -> Self {
        Self {
            config,
            refuse_oversized_limit: false,
            max_offset: None,
        }
    }
}
impl std::ops::Deref for ClientPaginationConfig {
    type Target = PaginationConfig;
    fn deref(&self) -> &Self::Target {
        &self.config
    }
}
impl ClientPaginationConfig {
    pub(crate) fn with_read_maximum(mut self, maximum: Option<i64>) -> Self {
        self.config = self.config.with_read_maximum(maximum);
        self
    }
    /// Return a copy that refuses, or reduces, a client page limit above
    /// `max_limit`; see [`Self::with_oversized_limit_refusal`].
    pub fn with_oversized_limit_refusal(mut self, refuse: bool) -> Self {
        self.refuse_oversized_limit = refuse;
        self
    }

    /// Return a copy that refuses a client page offset above `max_offset`
    /// with `PAGE_LIMIT_EXCEEDED`; `None` leaves offsets unbounded. A config
    /// built from a `PaginationConfig` starts with `None`; a `Database`'s
    /// [`client_pagination_config`](crate::db::Database::client_pagination_config)
    /// starts with [`PaginationConfig::DEFAULT_MAX_OFFSET`].
    pub fn with_max_offset(mut self, max_offset: Option<i64>) -> Self {
        self.max_offset = max_offset;
        self
    }

    /// The largest client page offset served, if one is configured.
    pub fn max_offset(&self) -> Option<i64> {
        self.max_offset
    }

    /// Check a client page offset against [`Self::with_max_offset`].
    ///
    /// Does nothing unless a maximum is configured. A negative offset is
    /// read as `0`, as everywhere else.
    ///
    /// # Errors
    ///
    /// Returns [`OrmErrorCode::PageLimitExceeded`](crate::graphql::errors::OrmErrorCode::PageLimitExceeded),
    /// the code of a refused page limit, with a message naming the requested
    /// offset and the maximum.
    pub fn admit_client_offset(
        &self,
        offset: Option<i64>,
    ) -> Result<(), crate::graphql::errors::OrmPublicError> {
        match (offset, self.max_offset) {
            (Some(offset), Some(maximum)) if offset > maximum.max(0) => {
                Err(crate::graphql::errors::OrmPublicError::with_message(
                    crate::graphql::errors::OrmErrorCode::PageLimitExceeded,
                    format!(
                        "requested offset {offset} exceeds the maximum page offset {}",
                        maximum.max(0)
                    ),
                ))
            }
            _ => Ok(()),
        }
    }

    /// Check a client page's limit and offset: [`Self::admit_client_limit`]
    /// and [`Self::admit_client_offset`].
    ///
    /// # Errors
    ///
    /// Returns `PAGE_LIMIT_EXCEEDED` as either check does.
    pub fn admit_client_page(
        &self,
        page: Option<&PageInput>,
    ) -> Result<(), crate::graphql::errors::OrmPublicError> {
        self.admit_client_limit(page.and_then(|page| page.limit))?;
        self.admit_client_offset(page.and_then(|page| page.offset))
    }

    /// Check a client page limit against [`Self::with_oversized_limit_refusal`].
    ///
    /// Does nothing unless the refusal is enabled and `limit` is above a
    /// configured `max_limit`.
    ///
    /// # Errors
    ///
    /// Returns [`OrmErrorCode::PageLimitExceeded`](crate::graphql::errors::OrmErrorCode::PageLimitExceeded)
    /// with a message naming the requested limit and the maximum. Both are
    /// values the client supplied or may be told.
    pub fn admit_client_limit(
        &self,
        limit: Option<i64>,
    ) -> Result<(), crate::graphql::errors::OrmPublicError> {
        if !self.refuse_oversized_limit {
            return Ok(());
        }
        match (limit, self.max_limit) {
            (Some(limit), Some(maximum)) if limit > maximum.max(0) => {
                Err(crate::graphql::errors::OrmPublicError::with_message(
                    crate::graphql::errors::OrmErrorCode::PageLimitExceeded,
                    format!(
                        "requested limit {limit} exceeds the maximum page limit {}",
                        maximum.max(0)
                    ),
                ))
            }
            _ => Ok(()),
        }
    }

    /// Resolve a client page like [`PaginationConfig::resolve_page`], after
    /// [`Self::admit_client_page`].
    ///
    /// Generated GraphQL resolvers use this. A custom resolver that takes a
    /// client `PageInput` should too, so the opt-in refusals cover it.
    ///
    /// # Errors
    ///
    /// Returns `PAGE_LIMIT_EXCEEDED` as [`Self::admit_client_page`] does.
    pub fn resolve_client_page(
        &self,
        page: Option<&PageInput>,
        apply_default_limit: bool,
    ) -> Result<PaginationRequest, crate::graphql::errors::OrmPublicError> {
        self.admit_client_page(page)?;
        Ok(self.resolve_page(page, apply_default_limit))
    }
}

/// Schema-local declared bound used by generated complexity expressions.
#[doc(hidden)]
pub struct DeclaredPageMaximum(pub Option<u32>);

// The upstream complexity callback has no schema-data accessor. Carry the
// schema's bound only for this validation future; scopes restore on exit and
// do not share values across schemas or concurrent tasks.
tokio::task_local! { static VALIDATING_PAGE_MAXIMUM: i64; }

/// Schema-local bridge from schema data to the upstream complexity callback.
#[doc(hidden)]
pub struct PageMaximumValidation;
impl async_graphql::extensions::ExtensionFactory for PageMaximumValidation {
    fn create(&self) -> std::sync::Arc<dyn async_graphql::extensions::Extension> {
        std::sync::Arc::new(Self)
    }
}
#[async_graphql::async_trait::async_trait]
impl async_graphql::extensions::Extension for PageMaximumValidation {
    async fn validation(
        &self,
        ctx: &async_graphql::extensions::ExtensionContext<'_>,
        next: async_graphql::extensions::NextValidation<'_>,
    ) -> Result<async_graphql::ValidationResult, Vec<async_graphql::ServerError>> {
        let maximum = ctx
            .data_opt::<DeclaredPageMaximum>()
            .and_then(|value| value.0)
            .map(i64::from)
            .unwrap_or(PaginationConfig::DEFAULT_MAX_LIMIT);
        VALIDATING_PAGE_MAXIMUM.scope(maximum, next.run(ctx)).await
    }
}

/// Return the bound of the schema currently being validated, or the legacy estimate.
#[doc(hidden)]
pub fn page_complexity_maximum() -> i64 {
    VALIDATING_PAGE_MAXIMUM
        .try_with(|maximum| *maximum)
        .unwrap_or(PaginationConfig::DEFAULT_MAX_LIMIT)
}

/// Check that the schema's compile-time maximum (100 when omitted) is the
/// maximum the database applies, for its schema-local complexity estimate.
///
/// # Panics
///
/// Panics when the two differ: the semantic catalogue would publish a bound
/// the database does not apply, and the complexity estimate would count
/// fewer rows than a query can return.
#[doc(hidden)]
pub fn admit_declared_page_maximum<B: OrmBackend>(
    database: &crate::db::Database<B>,
    declared: Option<u32>,
) {
    let Some(declared) = declared.map(i64::from) else {
        return;
    };
    let configured = database.pagination_config().max_limit;
    assert!(
        configured == Some(declared),
        "this schema's maximum page limit is {declared} (`schema_roots!(max_page_limit: ...)`, \
         100 when it declares none), but the Database applies {}; declare the maximum the \
         Database uses, or configure it with `DatabaseBuilder::max_page_limit(Some({declared}))`",
        match configured {
            Some(maximum) => format!("a maximum page limit of {maximum}"),
            None => "no maximum page limit".to_owned(),
        }
    );
}

/// Publish a schema's declared maximum page limit in one entity's semantic
/// metadata: every pageable relationship list takes it as its ceiling in
/// place of the compile-time default. Without a declaration the metadata is
/// returned unchanged.
#[doc(hidden)]
pub fn with_declared_page_maximum(
    mut metadata: super::super::GraphqlEntitySemanticMetadata,
    declared: Option<u32>,
) -> super::super::GraphqlEntitySemanticMetadata {
    let Some(declared) = declared else {
        return metadata;
    };
    for field in metadata.fields.iter_mut() {
        let pageable = field.relationship.as_ref().is_some_and(|relationship| {
            matches!(
                relationship.collection_bound,
                Some(super::super::GraphqlSemanticCollectionBound::Pageable { .. })
            )
        });
        if pageable
            && let super::super::GraphqlSemanticTypeRef::List {
                maximum_items: Some(maximum),
                ..
            } = &mut field.type_ref
        {
            *maximum = declared;
        }
    }
    metadata
}

/// Row bound of one Rust repository read. See
/// [`PaginationConfig::repository_bound`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RepositoryBound {
    /// Read at most this many rows; the caller asked for exactly this bound.
    Exact(i64),
    /// No limit was given: read one row past this maximum and refuse if it arrives.
    FailClosed(i64),
    /// No limit was given and no maximum is configured.
    Unbounded,
}

impl RepositoryBound {
    /// The `LIMIT` to render.
    pub(crate) fn sql_limit(self) -> Option<i64> {
        match self {
            Self::Exact(limit) => Some(limit),
            Self::FailClosed(maximum) => Some(maximum.saturating_add(1)),
            Self::Unbounded => None,
        }
    }

    /// The same bound capped at `cap` rows, for reads that need only a few.
    pub(crate) fn capped(self, cap: i64) -> Self {
        match self {
            Self::Exact(limit) => Self::Exact(limit.min(cap)),
            Self::FailClosed(_) | Self::Unbounded => Self::Exact(cap),
        }
    }

    /// Refuse a fail-closed read whose look-ahead row arrived.
    pub(crate) fn check_overflow(self, rows: usize) -> crate::Result<()> {
        if let Self::FailClosed(maximum) = self
            && i64::try_from(rows).unwrap_or(i64::MAX) > maximum
        {
            use crate::graphql::errors::{OrmErrorCode, OrmPublicError, sqlx_error_from_public};
            // The message names no row count: overflow is counted before row
            // policy, so a count would disclose rows the caller cannot see.
            return Err(sqlx_error_from_public(OrmPublicError::with_message(
                OrmErrorCode::PageLimitExceeded,
                "page limit exceeded; set an explicit limit and offset",
            )));
        }
        Ok(())
    }
}

/// Keep the candidates that satisfy the residual in-memory predicates and
/// slice `offset`/`limit` from them, as in-memory filtering does.
pub(crate) fn slice_matching_candidates<T>(
    candidates: Vec<(T, bool)>,
    limit: Option<i64>,
    offset: i64,
) -> Vec<T> {
    let rows = candidates
        .into_iter()
        .filter_map(|(row, matches)| matches.then_some(row))
        .skip(usize::try_from(offset.max(0)).unwrap_or(usize::MAX));
    match limit {
        Some(limit) => rows
            .take(usize::try_from(limit.max(0)).unwrap_or(usize::MAX))
            .collect(),
        None => rows.collect(),
    }
}

/// How a Rust repository read's row checks relate to its SQL.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RowCheckMode {
    /// No row policy is installed, so the row check gives the same answer for
    /// every row and SQL `LIMIT`/`OFFSET` already count the rows returned.
    Fixed,
    /// The SQL read carries the row authority (`Unrestricted`, or a
    /// `Complete` predicate the read applies to its query). `LIMIT`/`OFFSET` stay in SQL. If
    /// the row callback still refuses a row of a bounded page, the page is
    /// read again as a visible-row scan so it is never short.
    Authoritative,
    /// Rows are decided in Rust, so `limit` and `offset` count visible rows
    /// through a [`VisibleRowScan`].
    Residual,
}

/// Resolve the Repository-surface read decision for `T` once and classify the
/// read's row checks.
///
/// With `query`, the decision's SQL predicate (`Prefilter` or `Complete`) is
/// added to that query, so both the initial SQL window and any visible-row
/// scan carry it, and a `Complete` decision keeps the single SQL path. Without
/// one, the read's executor does not receive the predicate, so the row
/// callback stays the authority and `Complete` is residual for paging.
pub(crate) async fn repository_read_plan<T, B>(
    view: super::super::core::PolicyView<'_, B>,
    query: Option<&mut EntityQuery<T, B>>,
) -> crate::Result<RowCheckMode>
where
    T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    B: OrmBackend,
{
    repository_read_plan_as(
        view,
        None,
        super::super::core::EntityAccessSurface::Repository,
        query,
    )
    .await
}

/// [`repository_read_plan`] decided for an explicit request and surface.
pub(crate) async fn repository_read_plan_as<T, B>(
    view: super::super::core::PolicyView<'_, B>,
    ctx: Option<&async_graphql::Context<'_>>,
    surface: super::super::core::EntityAccessSurface,
    query: Option<&mut EntityQuery<T, B>>,
) -> crate::Result<RowCheckMode>
where
    T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    B: OrmBackend,
{
    let db = view.db;
    let visibility = db
        .read_visibility_as::<T>(view.authority, ctx, surface)
        .await
        .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
    let applies_predicate = query.is_some();
    if let Some(query) = query {
        *query = query
            .clone()
            .with_read_visibility(&visibility)
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
    }
    Ok(if db.row_policy().is_none() {
        RowCheckMode::Fixed
    } else {
        match visibility {
            super::super::ReadVisibility::Unrestricted => RowCheckMode::Authoritative,
            super::super::ReadVisibility::Complete(_) if applies_predicate => {
                RowCheckMode::Authoritative
            }
            _ => RowCheckMode::Residual,
        }
    })
}

/// One SQL batch of a [`VisibleRowScan`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ScanBatch {
    /// SQL `OFFSET` of the batch, in candidate rows.
    pub(crate) offset: i64,
    /// SQL `LIMIT` of the batch. The last batch the budget allows reads one
    /// row more than it examines, to learn whether more rows remain.
    pub(crate) fetch: i64,
    /// How many fetched rows the scan may examine.
    pub(crate) examine: usize,
}

/// Applies `offset` and `limit` to the visible rows of a read whose row checks
/// run in Rust.
///
/// The scan reads batches of candidate rows in the query's order, checks each
/// row, skips the first `skip` visible rows and collects up to `take` visible
/// rows, or every remaining visible row when `take` is `None`. It reads at
/// most `budget` candidate rows in total, plus one look-ahead row that is
/// never examined, so the budget covers the whole scan. When the budget runs out before the page is
/// complete and more rows remain, [`Self::next_batch`] fails with
/// `PAGE_LIMIT_EXCEEDED` instead of letting the read return a short page. The
/// error names no row count.
#[derive(Debug)]
pub(crate) struct VisibleRowScan {
    skip: u64,
    take: Option<u64>,
    budget: Option<u64>,
    position: u64,
    batch: u64,
    collected: u64,
    exhausted: bool,
    /// Whether a look-ahead row has already shown that rows remain past the
    /// budget.
    looked_ahead: bool,
    /// An unlimited read's `max_limit`: matching rows after the skipped ones
    /// are counted before row policy, and more than this many fail closed.
    overflow_after_skip: Option<u64>,
    matched_after_skip: u64,
}

impl VisibleRowScan {
    /// Batches grow up to this size while visible rows are sparse.
    const MAX_GROWN_BATCH: u64 = 1_000;

    /// Skip `skip` visible rows, then collect `take` of them, or all of the
    /// remaining visible rows when `take` is `None`.
    pub(crate) fn new(skip: i64, take: Option<i64>, budget: Option<i64>) -> Self {
        let count = |value: i64| u64::try_from(value).unwrap_or(0);
        Self {
            skip: count(skip),
            take: take.map(count),
            budget: budget.map(count),
            position: 0,
            batch: 0,
            collected: 0,
            exhausted: false,
            looked_ahead: false,
            overflow_after_skip: None,
            matched_after_skip: 0,
        }
    }

    /// Apply an unlimited read's fail-closed `max_limit` to the matching rows
    /// after the skipped visible rows, counted before row policy.
    pub(crate) fn with_overflow_after_skip(mut self, maximum: Option<i64>) -> Self {
        self.overflow_after_skip = maximum.map(|maximum| u64::try_from(maximum).unwrap_or(0));
        self
    }

    fn complete(&self) -> bool {
        // An empty page needs no rows, whatever the offset. An unlimited read
        // completes only when the rows run out.
        self.take == Some(0)
            || (self.skip == 0 && self.take.is_some_and(|take| self.collected >= take))
    }

    /// Whether the scan still needs rows.
    pub(crate) fn wants_more(&self) -> bool {
        !self.exhausted && !self.complete()
    }

    /// The next batch to read, or `None` when the page is complete or the
    /// matching rows are exhausted.
    ///
    /// # Errors
    ///
    /// `PAGE_LIMIT_EXCEEDED` when the scan budget is spent and more rows remain.
    pub(crate) fn next_batch(&mut self) -> crate::Result<Option<ScanBatch>> {
        self.next_batch_with_maximum(u64::MAX)
    }

    /// Keep candidate reads bounded after preflighting their payload sizes.
    pub(crate) fn next_size_checked_batch(&mut self) -> crate::Result<Option<ScanBatch>> {
        self.next_batch_with_maximum(Self::MAX_GROWN_BATCH)
    }

    fn next_batch_with_maximum(&mut self, maximum: u64) -> crate::Result<Option<ScanBatch>> {
        if !self.wants_more() {
            return Ok(None);
        }
        let needed = self.skip.saturating_add(match self.take {
            Some(take) => take - self.collected,
            // An unlimited read first asks for its whole fail-closed window.
            None => self
                .overflow_after_skip
                .map_or(Self::MAX_GROWN_BATCH, |maximum| maximum.saturating_add(1)),
        });
        let wanted = needed.max(self.batch).clamp(1, maximum);
        self.batch = wanted.saturating_mul(2).min(Self::MAX_GROWN_BATCH);
        let (examine, fetch) = match self.budget {
            // A spent budget still reads one row to learn whether any remain,
            // so an empty result is not refused.
            Some(0) if self.looked_ahead => return Err(scan_budget_exhausted()),
            Some(remaining) if wanted >= remaining => {
                self.looked_ahead = true;
                (remaining, remaining.saturating_add(1))
            }
            _ => (wanted, wanted),
        };
        let as_i64 = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
        Ok(Some(ScanBatch {
            offset: as_i64(self.position),
            fetch: as_i64(fetch),
            examine: usize::try_from(examine).unwrap_or(usize::MAX),
        }))
    }

    /// Count one examined candidate against an unlimited read's fail-closed
    /// `max_limit`, before row policy decides whether it is visible.
    ///
    /// # Errors
    ///
    /// `PAGE_LIMIT_EXCEEDED`, naming no row count, when more matching rows
    /// than the maximum follow the skipped rows.
    pub(crate) fn count_candidate(&mut self, matches: bool) -> crate::Result<()> {
        if let Some(maximum) = self.overflow_after_skip
            && matches
            && self.skip == 0
        {
            self.matched_after_skip += 1;
            let maximum = i64::try_from(maximum).unwrap_or(i64::MAX);
            RepositoryBound::FailClosed(maximum)
                .check_overflow(usize::try_from(self.matched_after_skip).unwrap_or(usize::MAX))?;
        }
        Ok(())
    }

    /// Record one examined row. Returns whether the caller keeps it.
    pub(crate) fn record(&mut self, visible: bool) -> bool {
        self.position += 1;
        if !visible {
            return false;
        }
        if self.skip > 0 {
            self.skip -= 1;
            return false;
        }
        self.collected += 1;
        true
    }

    /// Account for a finished batch that returned `fetched` rows, of which
    /// the caller examined `examined`.
    ///
    /// The rows ran out only when the batch came back short and every fetched
    /// row was examined. A scan that completed part-way through a batch has
    /// not run out of rows, so the rows after it are not lost.
    pub(crate) fn finish_batch(&mut self, batch: ScanBatch, fetched: usize, examined: usize) {
        if let Some(budget) = &mut self.budget {
            let read = fetched.min(batch.examine);
            *budget = budget.saturating_sub(u64::try_from(read).unwrap_or(u64::MAX));
        }
        if i64::try_from(fetched).unwrap_or(i64::MAX) < batch.fetch && examined == fetched {
            self.exhausted = true;
        }
    }

    /// Offset, in candidate rows, of the first row after the rows examined so
    /// far.
    #[cfg(test)]
    pub(crate) fn position(&self) -> i64 {
        i64::try_from(self.position).unwrap_or(i64::MAX)
    }
}

pub(crate) fn scan_budget_exhausted() -> sqlx::Error {
    use crate::graphql::errors::{OrmErrorCode, OrmPublicError, sqlx_error_from_public};
    sqlx_error_from_public(OrmPublicError::with_message(
        OrmErrorCode::PageLimitExceeded,
        "the row scan budget ran out before the page was complete; raise it with with_max_scanned_rows",
    ))
}

/// A resolved page window: how many rows to return and how many to skip.
#[derive(Clone, Debug, PartialEq)]
pub struct PaginationRequest {
    /// Maximum rows to return; `None` adds no `LIMIT`.
    pub limit: Option<i64>,
    /// Rows to skip before the first returned row. A negative value is treated as zero
    /// when the clause is rendered.
    pub offset: i64,
}

/// Query-safety limits applied to a generated GraphQL schema builder, by
/// [`SchemaLimits::apply`]. [`Default`] sets depth
/// [`DEFAULT_MAX_DEPTH`](Self::DEFAULT_MAX_DEPTH) and complexity
/// [`DEFAULT_MAX_COMPLEXITY`](Self::DEFAULT_MAX_COMPLEXITY); `None` disables that
/// check.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SchemaLimits {
    /// Maximum GraphQL query depth applied by generated `schema_builder` helpers.
    pub max_depth: Option<usize>,
    /// Maximum GraphQL query complexity applied by generated `schema_builder` helpers.
    pub max_complexity: Option<usize>,
}

impl Default for SchemaLimits {
    fn default() -> Self {
        Self {
            max_depth: Some(Self::DEFAULT_MAX_DEPTH),
            max_complexity: Some(Self::DEFAULT_MAX_COMPLEXITY),
        }
    }
}

impl SchemaLimits {
    /// Default GraphQL query depth cap for generated schemas.
    pub const DEFAULT_MAX_DEPTH: usize = 16;
    /// Default GraphQL query complexity cap for generated schemas.
    pub const DEFAULT_MAX_COMPLEXITY: usize = 20_000;

    /// Create limits with both depth and complexity checks disabled.
    pub const fn unbounded() -> Self {
        Self {
            max_depth: None,
            max_complexity: None,
        }
    }

    /// Return a copy with a different depth cap.
    pub const fn with_max_depth(mut self, max_depth: Option<usize>) -> Self {
        self.max_depth = max_depth;
        self
    }

    /// Return a copy with a different complexity cap.
    pub const fn with_max_complexity(mut self, max_complexity: Option<usize>) -> Self {
        self.max_complexity = max_complexity;
        self
    }

    /// Apply these limits to an async-graphql schema builder.
    pub fn apply<Query, Mutation, Subscription>(
        self,
        mut builder: async_graphql::SchemaBuilder<Query, Mutation, Subscription>,
    ) -> async_graphql::SchemaBuilder<Query, Mutation, Subscription> {
        if let Some(max_depth) = self.max_depth {
            builder = builder.limit_depth(max_depth);
        }
        if let Some(max_complexity) = self.max_complexity {
            builder = builder.limit_complexity(max_complexity);
        }
        builder
    }
}

impl From<&PageInput> for PaginationRequest {
    fn from(value: &PageInput) -> Self {
        PaginationConfig::default().resolve_page(Some(value), false)
    }
}

#[derive(async_graphql::InputObject, Clone, Debug, Default)]
#[cfg_attr(
    graphql_orm_field_case = "pascal",
    graphql(rename_fields = "PascalCase")
)]
#[cfg_attr(
    graphql_orm_field_case = "snake",
    graphql(rename_fields = "snake_case")
)]
#[cfg_attr(
    graphql_orm_field_case = "screaming_snake",
    graphql(rename_fields = "SCREAMING_SNAKE_CASE")
)]
#[cfg_attr(graphql_orm_field_case = "lower", graphql(rename_fields = "lowercase"))]
#[cfg_attr(graphql_orm_field_case = "upper", graphql(rename_fields = "UPPERCASE"))]
/// Offset pagination input shared by generated list, relation, and search APIs.
///
/// Generated connection resolvers combine this request input with
/// [`PaginationConfig`] from the runtime `Database`. The default config applies
/// a limit of [`PaginationConfig::DEFAULT_LIMIT`] (`50`) when this input or its
/// `limit` field is omitted, and clamps explicit limits to
/// [`PaginationConfig::DEFAULT_MAX_LIMIT`] (`100`). Use
/// [`PaginationConfig::legacy`] on `Database` for the previous 1000/1000 caps
/// during migration.
pub struct PageInput {
    /// Requested page size. Explicit limits are clamped by the runtime
    /// [`PaginationConfig`] before SQL rendering.
    pub limit: Option<i64>,
    /// Requested offset. Negative offsets are treated as `0`.
    pub offset: Option<i64>,
}

impl PageInput {
    /// Default max limit retained for compatibility with older callers.
    pub const MAX_LIMIT: i64 = PaginationConfig::DEFAULT_MAX_LIMIT;

    /// Return a non-negative offset for SQL rendering and in-memory slicing.
    pub fn offset(&self) -> i64 {
        self.offset.unwrap_or(0).max(0)
    }

    /// Return the explicit requested limit clamped by the default pagination
    /// config. This does not apply the default connection limit when the field
    /// is omitted.
    ///
    /// This compatibility helper cannot observe a `Database` handle's custom
    /// pagination configuration. Use [`Self::limit_with_config`] or
    /// [`PaginationConfig::resolve_page`] for application code that supports
    /// configured caps.
    #[deprecated(
        since = "0.2.17",
        note = "use PageInput::limit_with_config or PaginationConfig::resolve_page"
    )]
    pub fn limit(&self) -> Option<i64> {
        PaginationConfig::default().clamp_explicit_limit(self.limit)
    }

    /// Resolve this input with a caller-provided pagination config.
    pub fn limit_with_config(&self, config: PaginationConfig) -> Option<i64> {
        config.clamp_explicit_limit(self.limit)
    }
}
