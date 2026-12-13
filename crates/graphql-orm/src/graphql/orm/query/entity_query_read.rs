use super::super::core::{DbAuthContext, SqlValue};
use super::super::{OrmBackend, SqlxBackend};
use super::aggregate::AggregateFunction;
use super::entity_query::EntityQuery;
use super::expressions::{DeleteQuery, FilterExpression, RenderedQuery, SortExpression};
use super::pagination::{PaginationConfig, PaginationRequest};
use super::render::{
    SelectLock, render_aggregate_query, render_delete_query, render_select_query,
    render_select_query_parts,
};
use super::traits::{DatabaseEntity, DatabaseSchema, FromSqlRow, PoolProvider};
use crate::graphql::pagination::{Connection, Edge, PageInfo, encode_cursor};

impl<T, B> EntityQuery<T, B>
where
    T: DatabaseEntity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    B: OrmBackend,
{
    async fn fetch_unpaged_filtered<P>(&self, provider: &P) -> crate::Result<Vec<T>>
    where
        P: PoolProvider<B> + ?Sized,
    {
        let mut query = self.clone();
        query.page = None;
        query.fetch_all(provider).await
    }

    async fn fetch_unpaged_filtered_with_auth<P>(
        &self,
        provider: &P,
        auth: Option<&DbAuthContext>,
    ) -> crate::Result<Vec<T>>
    where
        P: PoolProvider<B> + ?Sized,
    {
        let mut query = self.clone();
        query.page = None;
        query.fetch_all_with_auth(provider, auth).await
    }

    /// Read every row of this query, or the [`Self::paginate`] page exactly.
    ///
    /// An explicit `page.limit` above the provider's maximum page limit (or
    /// this query's [`Self::with_max_limit`]) fails with
    /// `PAGE_LIMIT_EXCEEDED`; it is never reduced. Without a page the read
    /// is unbounded.
    pub async fn fetch_all<P>(&self, provider: &P) -> crate::Result<Vec<T>>
    where
        P: PoolProvider<B> + ?Sized,
    {
        let pagination_config = self.exact_page_config(provider.pagination_config())?;
        let rendered = self.render_select_with_config(pagination_config, false)?;
        let rows = B::fetch_rows(provider.pool(), &rendered.sql, &rendered.values).await?;
        provider.observe_read(&rendered.sql, rows.len());
        self.apply_in_memory_filtering(rows, pagination_config, false)
    }

    /// [`Self::fetch_all`] that also passes `auth` to the database as its authorization
    /// context (for database-level policies such as row-level security). Like
    /// `fetch_all` it applies no entity, field or row read policy of its own, and the
    /// same exact-or-refused page limit rules apply.
    pub async fn fetch_all_with_auth<P>(
        &self,
        provider: &P,
        auth: Option<&DbAuthContext>,
    ) -> crate::Result<Vec<T>>
    where
        P: PoolProvider<B> + ?Sized,
    {
        // Exact or refused, as for `fetch_all`.
        let pagination_config = self.exact_page_config(provider.pagination_config())?;
        let rendered = self.render_select_with_config(pagination_config, false)?;
        let rows =
            B::fetch_rows_with_auth(provider.pool(), &rendered.sql, &rendered.values, auth).await?;
        provider.observe_read(&rendered.sql, rows.len());
        self.apply_in_memory_filtering(rows, pagination_config, false)
    }

    pub(crate) async fn fetch_all_with_auth_and_pagination<P>(
        &self,
        provider: &P,
        auth: Option<&DbAuthContext>,
        pagination_config: PaginationConfig,
    ) -> crate::Result<Vec<T>>
    where
        P: PoolProvider<B> + ?Sized,
    {
        let rendered = self.render_select_with_config(pagination_config, false)?;
        let rows =
            B::fetch_rows_with_auth(provider.pool(), &rendered.sql, &rendered.values, auth).await?;
        provider.observe_read(&rendered.sql, rows.len());
        self.apply_in_memory_filtering(rows, pagination_config, false)
    }

    /// [`Self::fetch_all_with_auth_and_pagination`] with the database row each one
    /// was decoded from. The caller refuses filters that need in-memory matching.
    pub(crate) async fn fetch_rows_with_source<P>(
        &self,
        provider: &P,
        auth: Option<&DbAuthContext>,
        pagination_config: PaginationConfig,
    ) -> crate::Result<Vec<(B::Row, T)>>
    where
        P: PoolProvider<B> + ?Sized,
    {
        let rendered = self.render_select_with_config(pagination_config, false)?;
        let rows =
            B::fetch_rows_with_auth(provider.pool(), &rendered.sql, &rendered.values, auth).await?;
        provider.observe_read(&rendered.sql, rows.len());
        rows.into_iter()
            .map(|row| T::from_row(&row).map(|entity| (row, entity)))
            .collect()
    }

    /// [`Self::fetch_all`] on an executor. It cannot see a `Database`
    /// configuration, so an explicit page limit is checked against
    /// [`PaginationConfig::DEFAULT_MAX_LIMIT`] (or [`Self::with_max_limit`]):
    /// exact or refused, never reduced.
    pub async fn fetch_all_on<'e, E>(&self, executor: E) -> crate::Result<Vec<T>>
    where
        B: SqlxBackend,
        E: sqlx::Executor<'e, Database = <B as SqlxBackend>::Database> + Send + 'e,
    {
        let pagination = self.exact_page_config(PaginationConfig::default())?;
        self.fetch_all_on_with_pagination(executor, pagination)
            .await
    }

    /// [`Self::fetch_all_on`] with an explicit pagination configuration.
    pub(crate) async fn fetch_all_on_with_pagination<'e, E>(
        &self,
        executor: E,
        pagination: PaginationConfig,
    ) -> crate::Result<Vec<T>>
    where
        B: SqlxBackend,
        E: sqlx::Executor<'e, Database = <B as SqlxBackend>::Database> + Send + 'e,
    {
        let rendered = self.render_select_with_config(pagination, false)?;
        let rows = B::fetch_rows_on(executor, rendered.sql, rendered.values).await?;
        self.apply_in_memory_filtering(rows, pagination, false)
    }

    /// The first row [`Self::fetch_all`] returns, or `None`. It reads the whole result
    /// the query selects, so give the query a page limit of one when only one row is
    /// needed.
    pub async fn fetch_one<P>(&self, provider: &P) -> crate::Result<Option<T>>
    where
        P: PoolProvider<B> + ?Sized,
    {
        Ok(self.fetch_all(provider).await?.into_iter().next())
    }

    /// The first row [`Self::fetch_all_with_auth`] returns, or `None`. It reads the
    /// whole result the query selects, so give the query a page limit of one when only
    /// one row is needed.
    pub async fn fetch_one_with_auth<P>(
        &self,
        provider: &P,
        auth: Option<&DbAuthContext>,
    ) -> crate::Result<Option<T>>
    where
        P: PoolProvider<B> + ?Sized,
    {
        Ok(self
            .fetch_all_with_auth(provider, auth)
            .await?
            .into_iter()
            .next())
    }

    /// The first row [`Self::fetch_all_on`] returns, or `None`. It reads the whole
    /// result the query selects, so give the query a page limit of one when only one row
    /// is needed.
    pub async fn fetch_one_on<'e, E>(&self, executor: E) -> crate::Result<Option<T>>
    where
        B: SqlxBackend,
        E: sqlx::Executor<'e, Database = <B as SqlxBackend>::Database> + Send + 'e,
    {
        Ok(self.fetch_all_on(executor).await?.into_iter().next())
    }

    /// Count the rows the filter selects, ignoring ordering and the page. A query with
    /// in-memory filtering cannot count in SQL, so it fetches every matching row and
    /// counts them. Applies no entity, field or row read policy. Fails with
    /// `sqlx::Error::RowNotFound` if the database returns no count row.
    pub async fn count<P>(&self, provider: &P) -> crate::Result<i64>
    where
        P: PoolProvider<B> + ?Sized,
    {
        if self.requires_in_memory_filtering() {
            return Ok(self.fetch_unpaged_filtered(provider).await?.len() as i64);
        }
        let mut query = self.build_select_query()?;
        query.count_only = true;
        query.pagination = None;
        query.sorts.clear();
        let rendered = render_select_query(B::DIALECT, &query);
        let rows = B::fetch_rows(provider.pool(), &rendered.sql, &rendered.values).await?;
        let row = rows.first().ok_or(sqlx::Error::RowNotFound)?;
        B::try_get_i64(row, "count")
    }

    /// Count the rows whose `column` is not `NULL` among those the filter selects.
    /// `column` names a column or Rust field of `T` and is quoted by the ORM; an unknown
    /// one fails with `sqlx::Error::ColumnNotFound`. Fails with a protocol error for a
    /// filter that needs in-memory evaluation. Applies no entity, field or row read
    /// policy.
    pub async fn count_column<P>(&self, provider: &P, column: &str) -> crate::Result<i64>
    where
        P: PoolProvider<B> + ?Sized,
        T: DatabaseSchema,
    {
        let rendered = render_aggregate_query(
            B::DIALECT,
            &self.build_aggregate_query(AggregateFunction::Count, Some(column))?,
        );
        let rows = B::fetch_rows(provider.pool(), &rendered.sql, &rendered.values).await?;
        let row = rows.first().ok_or(sqlx::Error::RowNotFound)?;
        B::try_get_i64(row, "__gom_aggregate")
    }

    /// Largest value of `column` over the rows the filter selects, or `None` when there
    /// are none or every value is `NULL`. Column resolution and errors are as for
    /// [`Self::count_column`].
    pub async fn max_i64<P>(&self, provider: &P, column: &str) -> crate::Result<Option<i64>>
    where
        P: PoolProvider<B> + ?Sized,
        T: DatabaseSchema,
    {
        self.aggregate_optional_i64(provider, AggregateFunction::Max, column)
            .await
    }

    /// Smallest value of `column` over the rows the filter selects, or `None` when there
    /// are none or every value is `NULL`. Column resolution and errors are as for
    /// [`Self::count_column`].
    pub async fn min_i64<P>(&self, provider: &P, column: &str) -> crate::Result<Option<i64>>
    where
        P: PoolProvider<B> + ?Sized,
        T: DatabaseSchema,
    {
        self.aggregate_optional_i64(provider, AggregateFunction::Min, column)
            .await
    }

    /// Largest value of `column` over the rows the filter selects as a float, or `None`
    /// when there are none or every value is `NULL`. Column resolution and errors are as
    /// for [`Self::count_column`].
    pub async fn max_f64<P>(&self, provider: &P, column: &str) -> crate::Result<Option<f64>>
    where
        P: PoolProvider<B> + ?Sized,
        T: DatabaseSchema,
    {
        self.aggregate_optional_f64(provider, AggregateFunction::Max, column)
            .await
    }

    /// Smallest value of `column` over the rows the filter selects as a float, or `None`
    /// when there are none or every value is `NULL`. Column resolution and errors are as
    /// for [`Self::count_column`].
    pub async fn min_f64<P>(&self, provider: &P, column: &str) -> crate::Result<Option<f64>>
    where
        P: PoolProvider<B> + ?Sized,
        T: DatabaseSchema,
    {
        self.aggregate_optional_f64(provider, AggregateFunction::Min, column)
            .await
    }

    async fn aggregate_optional_i64<P>(
        &self,
        provider: &P,
        function: AggregateFunction,
        column: &str,
    ) -> crate::Result<Option<i64>>
    where
        P: PoolProvider<B> + ?Sized,
        T: DatabaseSchema,
    {
        let rendered = render_aggregate_query(
            B::DIALECT,
            &self.build_aggregate_query(function, Some(column))?,
        );
        let rows = B::fetch_rows(provider.pool(), &rendered.sql, &rendered.values).await?;
        let row = rows.first().ok_or(sqlx::Error::RowNotFound)?;
        B::try_get_optional_i64(row, "__gom_aggregate")
    }

    async fn aggregate_optional_f64<P>(
        &self,
        provider: &P,
        function: AggregateFunction,
        column: &str,
    ) -> crate::Result<Option<f64>>
    where
        P: PoolProvider<B> + ?Sized,
        T: DatabaseSchema,
    {
        let rendered = render_aggregate_query(
            B::DIALECT,
            &self.build_aggregate_query(function, Some(column))?,
        );
        let rows = B::fetch_rows(provider.pool(), &rendered.sql, &rendered.values).await?;
        let row = rows.first().ok_or(sqlx::Error::RowNotFound)?;
        B::try_get_optional_f64(row, "__gom_aggregate")
    }

    /// [`Self::count`] that also passes `auth` to the database as its authorization
    /// context. It applies no entity, field or row read policy of its own.
    pub async fn count_with_auth<P>(
        &self,
        provider: &P,
        auth: Option<&DbAuthContext>,
    ) -> crate::Result<i64>
    where
        P: PoolProvider<B> + ?Sized,
    {
        if self.requires_in_memory_filtering() {
            return Ok(self
                .fetch_unpaged_filtered_with_auth(provider, auth)
                .await?
                .len() as i64);
        }
        let mut query = self.build_select_query()?;
        query.count_only = true;
        query.pagination = None;
        query.sorts.clear();
        let rendered = render_select_query(B::DIALECT, &query);
        let rows =
            B::fetch_rows_with_auth(provider.pool(), &rendered.sql, &rendered.values, auth).await?;
        provider.observe_read(&rendered.sql, rows.len());
        let row = rows.first().ok_or(sqlx::Error::RowNotFound)?;
        B::try_get_i64(row, "count")
    }

    /// The statement that asks whether the filter selects any row. It names no
    /// column of `T` in its select list, so no row is decoded.
    ///
    /// `sorts` replaces the order of this query. It cannot change the answer, only
    /// steer the planner to where a row is likely; pass none where no place is. The
    /// filter must not need in-memory evaluation, which this statement cannot apply.
    pub(super) fn render_exists(&self, sorts: Vec<SortExpression>) -> crate::Result<RenderedQuery> {
        if self.requires_in_memory_filtering() {
            return Err(sqlx::Error::Protocol(
                "an existence read needs a filter that SQL can evaluate".into(),
            ));
        }
        let mut query = self.build_select_query()?;
        query.columns = vec!["1 AS found".to_string()];
        query.sorts = sorts;
        query.pagination = Some(PaginationRequest {
            limit: Some(1),
            offset: 0,
        });
        Ok(render_select_query(B::DIALECT, &query))
    }

    /// Whether the filter selects any row, as [`Self::render_exists`] asks it, passing
    /// `auth` to the database as its authorization context. Like
    /// [`Self::count_with_auth`] it applies no entity, field or row read policy beyond
    /// the visibility attached to this query.
    pub(crate) async fn exists_with_auth<P>(
        &self,
        provider: &P,
        auth: Option<&DbAuthContext>,
        sorts: Vec<SortExpression>,
    ) -> crate::Result<bool>
    where
        P: PoolProvider<B> + ?Sized,
    {
        let rendered = self.render_exists(sorts)?;
        let rows =
            B::fetch_rows_with_auth(provider.pool(), &rendered.sql, &rendered.values, auth).await?;
        provider.observe_read(&rendered.sql, rows.len());
        Ok(!rows.is_empty())
    }

    /// [`Self::count_column`] that also passes `auth` to the database as its
    /// authorization context. It applies no entity, field or row read policy of its own.
    pub async fn count_column_with_auth<P>(
        &self,
        provider: &P,
        auth: Option<&DbAuthContext>,
        column: &str,
    ) -> crate::Result<i64>
    where
        P: PoolProvider<B> + ?Sized,
        T: DatabaseSchema,
    {
        let rendered = render_aggregate_query(
            B::DIALECT,
            &self.build_aggregate_query(AggregateFunction::Count, Some(column))?,
        );
        let rows =
            B::fetch_rows_with_auth(provider.pool(), &rendered.sql, &rendered.values, auth).await?;
        provider.observe_read(&rendered.sql, rows.len());
        let row = rows.first().ok_or(sqlx::Error::RowNotFound)?;
        B::try_get_i64(row, "__gom_aggregate")
    }

    /// [`Self::max_i64`] that also passes `auth` to the database as its authorization
    /// context. It applies no entity, field or row read policy of its own.
    pub async fn max_i64_with_auth<P>(
        &self,
        provider: &P,
        auth: Option<&DbAuthContext>,
        column: &str,
    ) -> crate::Result<Option<i64>>
    where
        P: PoolProvider<B> + ?Sized,
        T: DatabaseSchema,
    {
        self.aggregate_optional_i64_with_auth(provider, auth, AggregateFunction::Max, column)
            .await
    }

    /// [`Self::min_i64`] that also passes `auth` to the database as its authorization
    /// context. It applies no entity, field or row read policy of its own.
    pub async fn min_i64_with_auth<P>(
        &self,
        provider: &P,
        auth: Option<&DbAuthContext>,
        column: &str,
    ) -> crate::Result<Option<i64>>
    where
        P: PoolProvider<B> + ?Sized,
        T: DatabaseSchema,
    {
        self.aggregate_optional_i64_with_auth(provider, auth, AggregateFunction::Min, column)
            .await
    }

    async fn aggregate_optional_i64_with_auth<P>(
        &self,
        provider: &P,
        auth: Option<&DbAuthContext>,
        function: AggregateFunction,
        column: &str,
    ) -> crate::Result<Option<i64>>
    where
        P: PoolProvider<B> + ?Sized,
        T: DatabaseSchema,
    {
        let rendered = render_aggregate_query(
            B::DIALECT,
            &self.build_aggregate_query(function, Some(column))?,
        );
        let rows =
            B::fetch_rows_with_auth(provider.pool(), &rendered.sql, &rendered.values, auth).await?;
        provider.observe_read(&rendered.sql, rows.len());
        let row = rows.first().ok_or(sqlx::Error::RowNotFound)?;
        B::try_get_optional_i64(row, "__gom_aggregate")
    }

    /// [`Self::count`] on a caller-supplied SQLx executor (a pool, a connection or a
    /// transaction). A query with in-memory filtering fetches and counts every matching
    /// row.
    pub async fn count_on<'e, E>(&self, executor: E) -> crate::Result<i64>
    where
        B: SqlxBackend,
        E: sqlx::Executor<'e, Database = <B as SqlxBackend>::Database> + Send + 'e,
    {
        if self.requires_in_memory_filtering() {
            let mut query = self.clone();
            query.page = None;
            return Ok(query.fetch_all_on(executor).await?.len() as i64);
        }
        let mut query = self.build_select_query()?;
        query.count_only = true;
        query.pagination = None;
        query.sorts.clear();
        let rendered = render_select_query(B::DIALECT, &query);
        let rows = B::fetch_rows_on(executor, rendered.sql, rendered.values).await?;
        let row = rows.first().ok_or(sqlx::Error::RowNotFound)?;
        B::try_get_i64(row, "count")
    }

    /// Build a delete statement, rendering an invalid filter as a predicate
    /// that cannot match any row.
    pub fn build_delete_sql(&self) -> (String, Vec<SqlValue>) {
        self.try_build_delete_sql().unwrap_or_else(|_| {
            let rendered = render_delete_query(
                B::DIALECT,
                &DeleteQuery {
                    table: T::TABLE_NAME,
                    filter: Some(FilterExpression::trusted_fragment("1 = 0", Vec::new())),
                },
            );
            (rendered.sql, rendered.values)
        })
    }

    /// Validate the accumulated filter and build a delete statement.
    pub fn try_build_delete_sql(&self) -> crate::Result<(String, Vec<SqlValue>)> {
        let filter = self.validated_filter()?;
        let rendered = render_delete_query(
            B::DIALECT,
            &DeleteQuery {
                table: T::TABLE_NAME,
                filter,
            },
        );
        Ok((rendered.sql, rendered.values))
    }

    /// The page configuration of one trusted connection read: the provider's,
    /// with this query's [`Self::with_max_limit`] maximum.
    ///
    /// An explicit [`Self::paginate`] limit is honoured exactly or refused,
    /// never reduced: a limit above the maximum fails with
    /// `PAGE_LIMIT_EXCEEDED`, and a negative one with `INVALID_INPUT`.
    /// Generated GraphQL resolvers resolve the client page first with
    /// [`ClientPaginationConfig::resolve_client_page`](super::pagination::ClientPaginationConfig::resolve_client_page).
    fn connection_pagination_config<P>(&self, provider: &P) -> crate::Result<PaginationConfig>
    where
        P: PoolProvider<B> + ?Sized,
    {
        self.exact_page_config(provider.pagination_config())
    }

    /// `config` with this query's [`Self::with_max_limit`] maximum, after
    /// checking an explicit [`Self::paginate`] limit against it: the limit is
    /// honoured exactly or refused with `PAGE_LIMIT_EXCEEDED` (a negative one
    /// with `INVALID_INPUT`), so resolving the page never reduces it.
    pub(super) fn exact_page_config(
        &self,
        config: PaginationConfig,
    ) -> crate::Result<PaginationConfig> {
        let config = config.with_read_maximum(self.max_limit);
        if let Some(limit) = self.page.as_ref().and_then(|page| page.limit) {
            config
                .checked_explicit_limit(limit)
                .map_err(crate::graphql::errors::sqlx_error_from_public)?;
        }
        Ok(config)
    }

    /// Read one offset page as a [`Connection`], with the exact total count of matching
    /// rows. Edge cursors are offset positions, not keyset cursors, and
    /// `has_next_page` is `offset + returned rows < total`.
    /// The page limit is exact or refused: a [`Self::paginate`] limit above the
    /// maximum page limit fails with `PAGE_LIMIT_EXCEEDED` and a negative one with
    /// `INVALID_INPUT`, and an offset above the provider's maximum page offset fails
    /// with `PAGE_LIMIT_EXCEEDED`. An omitted limit uses the default limit. Applies no
    /// entity, field or row read policy; generated resolvers apply those first.
    pub async fn fetch_connection<P>(&self, provider: &P) -> crate::Result<Connection<T>>
    where
        P: PoolProvider<B> + ?Sized,
    {
        let pagination_config = self.connection_pagination_config(provider)?;
        provider
            .client_pagination_config()
            .admit_client_offset(self.page.as_ref().and_then(|page| page.offset))
            .map_err(crate::graphql::errors::sqlx_error_from_public)?;
        if self.requires_in_memory_filtering() {
            let nodes = self.fetch_unpaged_filtered(provider).await?;
            let total = nodes.len() as i64;
            let page = pagination_config.resolve_page(self.page.as_ref(), true);
            let offset = page.offset.max(0) as usize;
            let limit = page.limit.map(|limit| limit.max(0) as usize);
            let page_nodes = if offset >= nodes.len() {
                Vec::new()
            } else {
                let iter = nodes.into_iter().skip(offset);
                match limit {
                    Some(limit) => iter.take(limit).collect(),
                    None => iter.collect(),
                }
            };
            let edges = page_nodes
                .into_iter()
                .enumerate()
                .map(|(index, node)| Edge {
                    node,
                    cursor: encode_cursor((offset + index) as i64),
                })
                .collect::<Vec<_>>();

            return Ok(Connection {
                page_info: PageInfo {
                    has_next_page: (offset as i64 + edges.len() as i64) < total,
                    has_previous_page: offset > 0,
                    start_cursor: edges.first().map(|edge| edge.cursor.clone()),
                    end_cursor: edges.last().map(|edge| edge.cursor.clone()),
                    total_count: Some(total),
                },
                edges,
            });
        }
        let page = pagination_config.resolve_page(self.page.as_ref(), true);
        let offset = page.offset.max(0) as usize;
        let mut count_query = self.build_select_query()?;
        count_query.count_only = true;
        count_query.pagination = None;
        count_query.sorts.clear();
        let count_rendered = render_select_query(B::DIALECT, &count_query);
        let row_rendered = render_select_query(
            B::DIALECT,
            &self.build_select_query_with_config(pagination_config, true)?,
        );
        let (count_rows, rows) = super::super::fetch_rows_pair_with_auth::<B>(
            provider.pool(),
            &count_rendered.sql,
            &count_rendered.values,
            &row_rendered.sql,
            &row_rendered.values,
            None,
        )
        .await?;
        provider.observe_read(&count_rendered.sql, count_rows.len());
        provider.observe_read(&row_rendered.sql, rows.len());
        let count_row = count_rows.first().ok_or(sqlx::Error::RowNotFound)?;
        let total = B::try_get_i64(count_row, "count")?;
        let nodes = rows
            .iter()
            .map(T::from_row)
            .collect::<Result<Vec<_>, _>>()?;
        let edges = nodes
            .into_iter()
            .enumerate()
            .map(|(index, node)| Edge {
                node,
                cursor: encode_cursor((offset + index) as i64),
            })
            .collect::<Vec<_>>();

        Ok(Connection {
            page_info: PageInfo {
                has_next_page: (offset as i64 + edges.len() as i64) < total,
                has_previous_page: offset > 0,
                start_cursor: edges.first().map(|edge| edge.cursor.clone()),
                end_cursor: edges.last().map(|edge| edge.cursor.clone()),
                total_count: Some(total),
            },
            edges,
        })
    }

    /// Fetch only selected connection components. Residual entity filters retain
    /// the complete read path; callers must apply residual authorization first.
    pub async fn fetch_connection_selected_with_auth<P>(
        &self,
        provider: &P,
        auth: Option<&DbAuthContext>,
        selection: crate::graphql::pagination::ConnectionSelection,
    ) -> crate::Result<Connection<T>>
    where
        P: PoolProvider<B> + ?Sized,
    {
        let pagination_config = self.connection_pagination_config(provider)?;
        provider
            .client_pagination_config()
            .admit_client_offset(self.page.as_ref().and_then(|page| page.offset))
            .map_err(crate::graphql::errors::sqlx_error_from_public)?;
        if self.requires_in_memory_filtering() || (selection.rows && selection.count) {
            return self.fetch_connection_with_auth(provider, auth).await;
        }
        let filter = self.validated_filter()?;
        let config = pagination_config;
        let page = config.resolve_page(self.page.as_ref(), true);
        let offset = page.offset.max(0);
        let limit = page.limit;
        let needs_rows = selection.rows || (selection.has_next_page && !selection.count);
        let mut nodes = Vec::new();
        let mut total = None;
        if selection.count {
            let rendered = render_select_query_parts(
                B::DIALECT,
                T::TABLE_NAME,
                T::column_names(),
                filter.as_ref(),
                &[],
                None,
                true,
                SelectLock::None,
            );
            let rows = super::super::fetch_rows_with_auth::<B>(
                provider.pool(),
                &rendered.sql,
                &rendered.values,
                auth,
            )
            .await?;
            provider.observe_read(&rendered.sql, rows.len());
            total = Some(B::try_get_i64(
                rows.first().ok_or(sqlx::Error::RowNotFound)?,
                "count",
            )?);
        }
        if needs_rows {
            let sorts = self.build_sorts();
            let mut row_pagination = self.resolve_query_pagination(config, true);
            if !selection.count
                && selection.has_next_page
                && let Some(pagination) = &mut row_pagination
            {
                pagination.limit = pagination.limit.map(|n| n.saturating_add(1));
            }
            let rendered = render_select_query_parts(
                B::DIALECT,
                T::TABLE_NAME,
                T::column_names(),
                filter.as_ref(),
                &sorts,
                row_pagination.as_ref(),
                false,
                SelectLock::None,
            );
            let rows = super::super::fetch_rows_with_auth::<B>(
                provider.pool(),
                &rendered.sql,
                &rendered.values,
                auth,
            )
            .await?;
            provider.observe_read(&rendered.sql, rows.len());
            nodes = rows
                .iter()
                .map(T::from_row)
                .collect::<Result<Vec<_>, _>>()?;
        }
        let page_len = limit.map_or(nodes.len() as i64, |n| (nodes.len() as i64).min(n.max(0)));
        let has_next_page = total.map_or_else(
            || limit.is_some_and(|n| nodes.len() as i64 > n),
            |total| {
                offset.saturating_add(limit.map_or((total - offset).max(0), |n| {
                    n.max(0).min((total - offset).max(0))
                })) < total
            },
        );
        nodes.truncate(page_len as usize);
        let edges: Vec<_> = nodes
            .into_iter()
            .enumerate()
            .map(|(i, node)| Edge {
                node,
                cursor: encode_cursor(offset + i as i64),
            })
            .collect();
        Ok(Connection {
            page_info: PageInfo {
                has_next_page,
                has_previous_page: offset > 0,
                start_cursor: edges.first().map(|e| e.cursor.clone()),
                end_cursor: edges.last().map(|e| e.cursor.clone()),
                total_count: total,
            },
            edges,
        })
    }

    /// [`Self::fetch_connection`] that also passes `auth` to the database as its
    /// authorization context. It applies no entity, field or row read policy of its own,
    /// and the same exact-or-refused page limit and offset rules apply.
    pub async fn fetch_connection_with_auth<P>(
        &self,
        provider: &P,
        auth: Option<&DbAuthContext>,
    ) -> crate::Result<Connection<T>>
    where
        P: PoolProvider<B> + ?Sized,
    {
        let pagination_config = self.connection_pagination_config(provider)?;
        provider
            .client_pagination_config()
            .admit_client_offset(self.page.as_ref().and_then(|page| page.offset))
            .map_err(crate::graphql::errors::sqlx_error_from_public)?;
        if self.requires_in_memory_filtering() {
            let nodes = self
                .fetch_unpaged_filtered_with_auth(provider, auth)
                .await?;
            let total = nodes.len() as i64;
            let page = pagination_config.resolve_page(self.page.as_ref(), true);
            let offset = page.offset.max(0) as usize;
            let limit = page.limit.map(|limit| limit.max(0) as usize);
            let page_nodes = if offset >= nodes.len() {
                Vec::new()
            } else {
                let iter = nodes.into_iter().skip(offset);
                match limit {
                    Some(limit) => iter.take(limit).collect(),
                    None => iter.collect(),
                }
            };
            let edges = page_nodes
                .into_iter()
                .enumerate()
                .map(|(index, node)| Edge {
                    node,
                    cursor: encode_cursor((offset + index) as i64),
                })
                .collect::<Vec<_>>();

            return Ok(Connection {
                page_info: PageInfo {
                    has_next_page: (offset as i64 + edges.len() as i64) < total,
                    has_previous_page: offset > 0,
                    start_cursor: edges.first().map(|edge| edge.cursor.clone()),
                    end_cursor: edges.last().map(|edge| edge.cursor.clone()),
                    total_count: Some(total),
                },
                edges,
            });
        }
        let mut count_query = self.build_select_query()?;
        count_query.count_only = true;
        count_query.pagination = None;
        count_query.sorts.clear();
        let count_rendered = render_select_query(B::DIALECT, &count_query);
        let row_rendered = render_select_query(
            B::DIALECT,
            &self.build_select_query_with_config(pagination_config, true)?,
        );
        let (count_rows, rows) = super::super::fetch_rows_pair_with_auth::<B>(
            provider.pool(),
            &count_rendered.sql,
            &count_rendered.values,
            &row_rendered.sql,
            &row_rendered.values,
            auth,
        )
        .await?;
        provider.observe_read(&count_rendered.sql, count_rows.len());
        provider.observe_read(&row_rendered.sql, rows.len());
        let count_row = count_rows.first().ok_or(sqlx::Error::RowNotFound)?;
        let total = B::try_get_i64(count_row, "count")?;
        let page = pagination_config.resolve_page(self.page.as_ref(), true);
        let offset = page.offset.max(0) as usize;
        let nodes = rows
            .iter()
            .map(T::from_row)
            .collect::<Result<Vec<_>, _>>()?;
        let edges = nodes
            .into_iter()
            .enumerate()
            .map(|(index, node)| Edge {
                node,
                cursor: encode_cursor((offset + index) as i64),
            })
            .collect::<Vec<_>>();

        Ok(Connection {
            page_info: PageInfo {
                has_next_page: (offset as i64 + edges.len() as i64) < total,
                has_previous_page: offset > 0,
                start_cursor: edges.first().map(|edge| edge.cursor.clone()),
                end_cursor: edges.last().map(|edge| edge.cursor.clone()),
                total_count: Some(total),
            },
            edges,
        })
    }
}
