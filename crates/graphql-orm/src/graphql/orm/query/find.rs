use super::super::core::SqlValue;
use super::super::{DefaultBackend, OrmBackend, SqlxBackend};
use super::entity_query::EntityQuery;
use super::expressions::SelectQuery;
use super::filter_sql::filter_expression_from_raw_parts;
use super::pagination::PaginationConfig;
use super::render::render_select_query;
use super::traits::{
    DatabaseEntity, DatabaseFilter, DatabaseOrderBy, DatabaseOrderField, DatabaseSchema,
    FromSqlRow, OrderDirection, PoolProvider, invalid_filter_input,
};
use std::marker::PhantomData;

struct PoolRef<'a, B: OrmBackend> {
    pool: &'a B::Pool,
}

impl<B: OrmBackend> PoolProvider<B> for PoolRef<'_, B> {
    fn pool(&self) -> &B::Pool {
        self.pool
    }
}

/// Pool-bound read builder behind generated `find()` helpers for entity `T` with
/// filter `W` and ordering `O`.
/// It is a trusted repository read: it applies no entity, field or row read policy
/// and passes no database authorization context. A page limit is checked against
/// [`PaginationConfig::DEFAULT_MAX_LIMIT`] (or [`Self::with_max_limit`]) and is exact
/// or refused, never reduced.
pub struct FindQuery<'a, T, W, O, B: OrmBackend = DefaultBackend>
where
    T: DatabaseEntity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    pool: &'a B::Pool,
    query: EntityQuery<T, B>,
    max_limit: Option<i64>,
    _marker: PhantomData<(W, O, B)>,
}

/// Largest `limit` the generated `search_similar` helper accepts.
pub const SIMILAR_SEARCH_MAX_LIMIT: i64 = 1_000;

/// Candidate rows `search_similar` reads per requested result, so fuzzy
/// filtering can still fill the requested page.
pub const SIMILAR_SEARCH_CANDIDATE_FACTOR: i64 = 5;

/// Check a generated `search_similar` limit and return its candidate bound.
///
/// # Errors
///
/// Returns `INVALID_INPUT` for a negative limit and `PAGE_LIMIT_EXCEEDED` for
/// a limit above [`SIMILAR_SEARCH_MAX_LIMIT`].
#[doc(hidden)]
pub fn similar_search_candidate_limit(limit: i64) -> crate::Result<i64> {
    use crate::graphql::errors::{OrmErrorCode, OrmPublicError, sqlx_error_from_public};
    if limit < 0 {
        return Err(sqlx_error_from_public(OrmPublicError::with_message(
            OrmErrorCode::InvalidInput,
            "requested limit must not be negative",
        )));
    }
    if limit > SIMILAR_SEARCH_MAX_LIMIT {
        return Err(sqlx_error_from_public(OrmPublicError::with_message(
            OrmErrorCode::PageLimitExceeded,
            format!(
                "requested limit {limit} exceeds the similar-search maximum {SIMILAR_SEARCH_MAX_LIMIT}"
            ),
        )));
    }
    limit
        .checked_mul(SIMILAR_SEARCH_CANDIDATE_FACTOR)
        .ok_or_else(|| {
            sqlx_error_from_public(OrmPublicError::with_message(
                OrmErrorCode::PageLimitExceeded,
                "similar-search candidate bound overflow",
            ))
        })
}

impl<'a, T, W, O, B> FindQuery<'a, T, W, O, B>
where
    B: OrmBackend,
    T: DatabaseEntity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    W: DatabaseFilter + Clone + Send + Sync + 'static,
{
    /// Start an unfiltered, unordered, unpaged read over `pool`.
    pub fn new(pool: &'a B::Pool) -> Self {
        Self {
            pool,
            query: EntityQuery::new(),
            max_limit: None,
            _marker: PhantomData,
        }
    }

    /// Add a filter. Repeated calls combine with `AND`. Predicates SQL cannot express are
    /// re-checked in memory on the fetched rows.
    pub fn filter(mut self, filter: W) -> Self {
        self.query = self.query.filter_with_entity_matching(&filter);
        self
    }

    /// Add an ordering term. Terms apply in call order. An invalid ordering makes the
    /// fetch fail rather than this call.
    pub fn order_by(mut self, order: O) -> Self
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
        fields: impl IntoIterator<Item = (K, OrderDirection)>,
    ) -> Self
    where
        O: DatabaseOrderBy,
        K: DatabaseOrderField<OrderBy = O>,
    {
        for (field, direction) in fields {
            self = self.order_by(field.order(direction));
        }
        self
    }

    /// Read at most `limit` rows, exactly. A pool-bound query cannot see a
    /// `Database` configuration, so a limit above
    /// [`PaginationConfig::DEFAULT_MAX_LIMIT`] fails with `PAGE_LIMIT_EXCEEDED`
    /// instead of being reduced. Without a limit the read is unbounded.
    pub fn limit(mut self, limit: i64) -> Self {
        let mut page = self.query.page.unwrap_or_default();
        page.limit = Some(limit);
        self.query.page = Some(page);
        self
    }

    /// Override [`PaginationConfig::DEFAULT_MAX_LIMIT`] for this read only.
    ///
    /// Trusted internal reads that carry their own bound use this. A
    /// [`Self::limit`] above `maximum` still fails with `PAGE_LIMIT_EXCEEDED`.
    /// Never pass a value a client chose without validating it first. A
    /// negative `maximum` is treated as `0`.
    pub fn with_max_limit(mut self, maximum: i64) -> Self {
        self.max_limit = Some(maximum.max(0));
        self
    }

    fn check_limit(&self) -> crate::Result<()> {
        if let Some(limit) = self.query.page.as_ref().and_then(|page| page.limit) {
            PaginationConfig::default()
                .with_read_maximum(self.max_limit)
                .checked_explicit_limit(limit)
                .map_err(crate::graphql::errors::sqlx_error_from_public)?;
        }
        Ok(())
    }

    /// Skip `offset` rows before the first returned row.
    pub fn offset(mut self, offset: i64) -> Self {
        let mut page = self.query.page.unwrap_or_default();
        page.offset = Some(offset);
        self.query.page = Some(page);
        self
    }

    /// Fetch every matching row, or at most [`Self::limit`] rows. A limit above the
    /// maximum page limit fails with `PAGE_LIMIT_EXCEEDED` and a negative one with
    /// `INVALID_INPUT`, before any SQL runs. Without a limit the read is unbounded.
    pub async fn fetch_all(self) -> crate::Result<Vec<T>> {
        self.check_limit()?;
        // The limit is checked above, so the read applies it exactly.
        self.query
            .fetch_all_with_auth_and_pagination(
                &PoolRef { pool: self.pool },
                None,
                PaginationConfig::unbounded(),
            )
            .await
    }

    /// [`Self::fetch_all`] on a caller-supplied SQLx executor (a pool, a connection or
    /// a transaction).
    pub async fn fetch_all_on<'e, E>(self, executor: E) -> crate::Result<Vec<T>>
    where
        B: SqlxBackend,
        E: sqlx::Executor<'e, Database = <B as SqlxBackend>::Database> + Send + 'e,
    {
        self.check_limit()?;
        self.query
            .fetch_all_on_with_pagination(executor, PaginationConfig::unbounded())
            .await
    }

    /// The first row [`Self::fetch_all`] returns, or `None`. It reads the whole result
    /// the query selects, so set [`Self::limit`] to one when only one row is needed.
    pub async fn fetch_one(self) -> crate::Result<Option<T>> {
        Ok(self.fetch_all().await?.into_iter().next())
    }

    /// The first row [`Self::fetch_all_on`] returns, or `None`. It reads the whole
    /// result the query selects, so set [`Self::limit`] to one when only one row is
    /// needed.
    pub async fn fetch_one_on<'e, E>(self, executor: E) -> crate::Result<Option<T>>
    where
        B: SqlxBackend,
        E: sqlx::Executor<'e, Database = <B as SqlxBackend>::Database> + Send + 'e,
    {
        self.check_limit()?;
        Ok(self
            .query
            .fetch_all_on_with_pagination(executor, PaginationConfig::unbounded())
            .await?
            .into_iter()
            .next())
    }

    /// Count the rows the filter selects, ignoring ordering and page. A filter with
    /// in-memory predicates makes the count fetch and count every matching row.
    pub async fn count(self) -> crate::Result<i64> {
        self.query.count(&PoolRef { pool: self.pool }).await
    }

    /// Count the non-`NULL` values of `column` among the rows the filter selects. An
    /// unknown column fails with `sqlx::Error::ColumnNotFound`, and a filter with
    /// in-memory predicates fails with a protocol error.
    pub async fn count_column(self, column: &str) -> crate::Result<i64>
    where
        T: DatabaseSchema,
    {
        self.query
            .count_column(&PoolRef { pool: self.pool }, column)
            .await
    }

    /// Largest value of `column` among the selected rows, or `None` when there are none
    /// or every value is `NULL`. Errors are as for [`Self::count_column`].
    pub async fn max_i64(self, column: &str) -> crate::Result<Option<i64>>
    where
        T: DatabaseSchema,
    {
        self.query
            .max_i64(&PoolRef { pool: self.pool }, column)
            .await
    }

    /// Smallest value of `column` among the selected rows, or `None` when there are none
    /// or every value is `NULL`. Errors are as for [`Self::count_column`].
    pub async fn min_i64(self, column: &str) -> crate::Result<Option<i64>>
    where
        T: DatabaseSchema,
    {
        self.query
            .min_i64(&PoolRef { pool: self.pool }, column)
            .await
    }

    /// Largest value of `column` among the selected rows as a float, or `None` when
    /// there are none or every value is `NULL`. Errors are as for [`Self::count_column`].
    pub async fn max_f64(self, column: &str) -> crate::Result<Option<f64>>
    where
        T: DatabaseSchema,
    {
        self.query
            .max_f64(&PoolRef { pool: self.pool }, column)
            .await
    }

    /// Smallest value of `column` among the selected rows as a float, or `None` when
    /// there are none or every value is `NULL`. Errors are as for [`Self::count_column`].
    pub async fn min_f64(self, column: &str) -> crate::Result<Option<f64>>
    where
        T: DatabaseSchema,
    {
        self.query
            .min_f64(&PoolRef { pool: self.pool }, column)
            .await
    }

    /// [`Self::count`] on a caller-supplied SQLx executor (a pool, a connection or a
    /// transaction).
    pub async fn count_on<'e, E>(self, executor: E) -> crate::Result<i64>
    where
        B: SqlxBackend,
        E: sqlx::Executor<'e, Database = <B as SqlxBackend>::Database> + Send + 'e,
    {
        self.query.count_on(executor).await
    }

    /// Whether at least one row matches. It counts every matching row rather than
    /// stopping at the first.
    pub async fn exists(self) -> crate::Result<bool> {
        Ok(self.count().await? > 0)
    }

    /// [`Self::exists`] on a caller-supplied SQLx executor (a pool, a connection or a
    /// transaction).
    pub async fn exists_on<'e, E>(self, executor: E) -> crate::Result<bool>
    where
        B: SqlxBackend,
        E: sqlx::Executor<'e, Database = <B as SqlxBackend>::Database> + Send + 'e,
    {
        Ok(self.query.count_on(executor).await? > 0)
    }
}

/// Pool-bound count of the rows of entity `T` that match filter `W`. A trusted
/// repository read that applies no entity, field or row read policy.
pub struct EntityCountQuery<'a, T, W, B: OrmBackend = DefaultBackend>
where
    T: DatabaseEntity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    pool: &'a B::Pool,
    query: EntityQuery<T, B>,
    _marker: PhantomData<W>,
}

impl<'a, T, W, B> EntityCountQuery<'a, T, W, B>
where
    B: OrmBackend,
    T: DatabaseEntity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    W: DatabaseFilter + Clone + Send + Sync + 'static,
{
    /// Start an unfiltered count over `pool`.
    pub fn new(pool: &'a B::Pool) -> Self {
        Self {
            pool,
            query: EntityQuery::new(),
            _marker: PhantomData,
        }
    }

    /// Add a filter. Repeated calls combine with `AND`. Predicates SQL cannot express are
    /// re-checked in memory on the fetched rows.
    pub fn filter(mut self, filter: &W) -> Self {
        self.query = self.query.filter_with_entity_matching(filter);
        self
    }

    /// Count the matching rows. A filter with in-memory predicates makes the count fetch
    /// and count every matching row.
    pub async fn count(self) -> crate::Result<i64> {
        self.query.count(&PoolRef { pool: self.pool }).await
    }

    /// [`Self::count`] on a caller-supplied SQLx executor (a pool, a connection or a
    /// transaction).
    pub async fn count_on<'e, E>(self, executor: E) -> crate::Result<i64>
    where
        B: SqlxBackend,
        E: sqlx::Executor<'e, Database = <B as SqlxBackend>::Database> + Send + 'e,
    {
        self.query.count_on(executor).await
    }
}

/// Pool-bound count over a named table with typed filter `W`, without an entity. A
/// trusted repository read that applies no read policy.
pub struct CountQuery<'a, W, B: OrmBackend = DefaultBackend> {
    pool: &'a B::Pool,
    table: &'static str,
    filters: Vec<String>,
    values: Vec<SqlValue>,
    filter_is_valid: bool,
    _marker: PhantomData<(W, B)>,
}

impl<'a, W, B> CountQuery<'a, W, B>
where
    B: OrmBackend,
    W: DatabaseFilter,
{
    /// Start an unfiltered count over `table`, which is quoted as an identifier path
    /// when rendered.
    pub fn new(pool: &'a B::Pool, table: &'static str) -> Self {
        Self {
            pool,
            table,
            filters: Vec::new(),
            values: Vec::new(),
            filter_is_valid: true,
            _marker: PhantomData,
        }
    }

    /// Add a filter. Repeated calls combine with `AND`. Only the filter's SQL conditions
    /// are used, so predicates SQL cannot express are not applied.
    pub fn filter(mut self, filter: &W) -> Self {
        self.filter_is_valid &= filter.validate().is_ok();
        let (conds, values) = filter.to_sql_conditions();
        self.filters.extend(conds);
        self.values.extend(values);
        self
    }

    /// Count the matching rows. An invalid filter fails with `INVALID_INPUT` before any
    /// SQL runs, and a missing count row fails with `sqlx::Error::RowNotFound`.
    pub async fn count(self) -> crate::Result<i64> {
        if !self.filter_is_valid {
            return Err(invalid_filter_input());
        }
        let rendered = render_select_query(
            B::DIALECT,
            &SelectQuery {
                table: self.table,
                columns: Vec::new(),
                filter: filter_expression_from_raw_parts(B::DIALECT, &self.filters, &self.values),
                sorts: Vec::new(),
                pagination: None,
                count_only: true,
            },
        );
        let rows = B::fetch_rows(self.pool, &rendered.sql, &rendered.values).await?;
        let row = rows.first().ok_or(sqlx::Error::RowNotFound)?;
        B::try_get_i64(row, "count")
    }

    /// [`Self::count`] on a caller-supplied SQLx executor (a pool, a connection or a
    /// transaction).
    pub async fn count_on<'e, E>(self, executor: E) -> crate::Result<i64>
    where
        B: SqlxBackend,
        E: sqlx::Executor<'e, Database = <B as SqlxBackend>::Database> + Send + 'e,
    {
        if !self.filter_is_valid {
            return Err(invalid_filter_input());
        }
        let rendered = render_select_query(
            B::DIALECT,
            &SelectQuery {
                table: self.table,
                columns: Vec::new(),
                filter: filter_expression_from_raw_parts(B::DIALECT, &self.filters, &self.values),
                sorts: Vec::new(),
                pagination: None,
                count_only: true,
            },
        );
        let rows = B::fetch_rows_on(executor, rendered.sql, rendered.values).await?;
        let row = rows.first().ok_or(sqlx::Error::RowNotFound)?;
        B::try_get_i64(row, "count")
    }
}
