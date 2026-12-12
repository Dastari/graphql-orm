use super::super::core::{DbAuthContext, SqlValue};
use super::super::dialect::SqlDialect;
use super::super::{DefaultBackend, OrmBackend};
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
use super::super::{MutationContext, WriteBackend};
use super::ReadProjection;
use super::aggregate::residual_visibility_refused;
use super::expressions::{
    FilterExpression, RenderedQuery, SelectQuery, SortExpression, entity_sort_orders_by_column,
};
use super::filter_sql::{
    bind_count_mismatch, binds_pair_up, ensure_composable_sort, ensure_composable_sql,
    filter_expression_from_raw_parts, split_filter_binds,
};
use super::pagination::{PageInput, PaginationConfig, RepositoryBound};
use super::render::render_select_query;
use super::traits::{
    DatabaseEntity, DatabaseFilter, DatabaseOrderBy, DatabaseOrderField, Entity, OrderDirection,
    invalid_filter_input,
};
use std::marker::PhantomData;

#[derive(Clone)]
struct ProjectionQueryState<P, B: OrmBackend>
where
    P: ReadProjection<B>,
{
    where_clauses: Vec<String>,
    values: Vec<SqlValue>,
    /// Each ordering term with the values its clause binds: a prepared
    /// relation-count term carries the target's visibility predicate values.
    order_sorts: Vec<SortExpression>,
    limit: Option<i64>,
    max_limit: Option<i64>,
    requires_in_memory_filtering: bool,
    filter_is_valid: bool,
    /// Whether every clause was added with exactly the bind values its
    /// placeholders take.
    binds_paired: bool,
    /// Whether a filter or ordering carries a read policy inside its own
    /// SQL: a related-row filter or relation-count ordering.
    carries_policy: bool,
    _marker: PhantomData<(P, B)>,
}

/// Which projection read is being bounded.
#[derive(Clone, Copy)]
enum ProjectionRead {
    All,
    First,
    OptionalOne,
}

impl<P, B> ProjectionQueryState<P, B>
where
    B: OrmBackend,
    P: ReadProjection<B>,
{
    fn new() -> Self {
        Self {
            where_clauses: Vec::new(),
            values: Vec::new(),
            order_sorts: Vec::new(),
            limit: None,
            max_limit: None,
            requires_in_memory_filtering: false,
            filter_is_valid: true,
            binds_paired: true,
            carries_policy: false,
            _marker: PhantomData,
        }
    }

    fn filter(mut self, filter: P::Filter) -> Self {
        self.filter_is_valid &= filter.validate().is_ok();
        self.carries_policy |= filter.has_request_authorized_predicates();
        if filter.requires_in_memory_filtering(B::DIALECT) {
            self.requires_in_memory_filtering = true;
        } else {
            let (conditions, values) = filter.to_sql_conditions();
            self.binds_paired &= binds_pair_up(B::DIALECT, &conditions, values.len());
            self.where_clauses.extend(conditions);
            self.values.extend(values);
        }
        self
    }

    /// The accumulated filter. Where a read policy is composed with it
    /// (`policed`), each clause takes exactly its own bind values, or the
    /// statement is refused with `AUTHORIZATION_MISCONFIGURED`; otherwise
    /// the clauses are passed through as written.
    fn checked_filter(&self, policed: bool) -> crate::Result<Option<FilterExpression>> {
        if !policed && !self.carries_policy {
            return Ok(filter_expression_from_raw_parts(
                B::DIALECT,
                &self.where_clauses,
                &self.values,
            ));
        }
        if !self.binds_paired {
            return Err(bind_count_mismatch());
        }
        for clause in &self.where_clauses {
            ensure_composable_sql(B::DIALECT, clause)?;
        }
        for sort in &self.order_sorts {
            ensure_composable_sort(B::DIALECT, &sort.clause, sort.values.len())?;
        }
        split_filter_binds(B::DIALECT, &self.where_clauses, &self.values)
    }

    fn order_by(mut self, order: P::Order) -> Self {
        self.filter_is_valid &= order.validate_order().is_ok();
        self.carries_policy |= order.requires_context();
        if let Some(sort) = order.to_sort_expression() {
            self.order_sorts.push(sort);
        }
        self
    }

    fn where_columns(mut self, columns: &[&str], values: Vec<SqlValue>) -> Self {
        debug_assert_eq!(columns.len(), values.len());
        self.where_clauses
            .extend(columns.iter().enumerate().map(|(index, column)| {
                format!(
                    "{} = {}",
                    B::DIALECT.quote_identifier_path(column),
                    B::DIALECT.placeholder(index + 1)
                )
            }));
        self.values.extend(values);
        self
    }

    fn limit(mut self, limit: i64) -> Self {
        self.limit = Some(limit);
        self
    }

    fn with_max_limit(mut self, maximum: i64) -> Self {
        self.max_limit = Some(maximum.max(0));
        self
    }

    /// Resolve the bound of one fetch.
    fn bound(
        &self,
        pagination_config: PaginationConfig,
        read: ProjectionRead,
    ) -> crate::Result<RepositoryBound> {
        let pagination_config = pagination_config.with_read_maximum(self.max_limit);
        match read {
            ProjectionRead::All => pagination_config.repository_bound(self.limit),
            ProjectionRead::First => Ok(pagination_config.repository_bound(self.limit)?.capped(1)),
            // The cardinality look-ahead ignores the limit and the configured
            // maximum, so a second matching row is never hidden.
            ProjectionRead::OptionalOne => Ok(RepositoryBound::Exact(2)),
        }
    }

    /// Render with an already resolved bound, applied exactly.
    fn render(
        &self,
        bound: RepositoryBound,
        filter: Option<FilterExpression>,
        visibility: Option<&FilterExpression>,
    ) -> RenderedQuery {
        let entity_default = <P::Entity as DatabaseEntity>::DEFAULT_SORT;
        let mut sorts = if self.order_sorts.is_empty() {
            vec![SortExpression {
                clause: entity_default.to_string(),
                values: Vec::new(),
            }]
        } else {
            self.order_sorts.clone()
        };
        for primary_key in <P::Entity as DatabaseEntity>::PRIMARY_KEYS {
            if !sorts.iter().any(|sort| {
                entity_sort_orders_by_column::<P::Entity>(B::DIALECT, &sort.clause, primary_key)
            }) {
                sorts.push(SortExpression {
                    clause: format!("{} ASC", B::DIALECT.render_identifier_path(primary_key)),
                    values: Vec::new(),
                });
            }
        }
        let page = PageInput {
            limit: bound.sql_limit(),
            offset: None,
        };
        render_select_query(
            B::DIALECT,
            &SelectQuery {
                table: <P::Entity as DatabaseEntity>::TABLE_NAME,
                columns: P::COLUMNS
                    .iter()
                    .map(|column| (*column).to_string())
                    .collect(),
                filter: match (filter, visibility) {
                    (Some(filter), Some(policy)) => {
                        Some(FilterExpression::And(vec![filter, policy.clone()]))
                    }
                    (filter, None) => filter,
                    (None, Some(policy)) => Some(policy.clone()),
                },
                sorts,
                pagination: Some(PaginationConfig::unbounded().resolve_page(Some(&page), false)),
                count_only: false,
            },
        )
    }

    fn validate(&self) -> crate::Result<()> {
        if !self.filter_is_valid {
            return Err(invalid_filter_input());
        }
        if self.requires_in_memory_filtering {
            return Err(sqlx::Error::Protocol(
                "projection filter requires full-entity in-memory evaluation and was rejected"
                    .to_string(),
            ));
        }
        Ok(())
    }

    fn decode(rows: Vec<B::Row>) -> crate::Result<Vec<P>> {
        rows.iter().map(P::from_row).collect()
    }
}

async fn ensure_projection_access<P, B>(
    view: super::super::core::PolicyView<'_, B>,
) -> crate::Result<super::super::ReadVisibility>
where
    B: OrmBackend,
    P: ReadProjection<B>,
{
    let metadata = P::Entity::metadata();
    let db = view.db;
    db.ensure_entity_access_as(
        view.authority,
        None,
        metadata.entity_name,
        metadata.read_policy,
        super::super::core::EntityAccessKind::Read,
        super::super::core::EntityAccessSurface::Repository,
    )
    .await
    .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
    for selected in P::FIELD_NAMES {
        let Some(field) = <P::Entity as Entity>::repository_field_policies()
            .iter()
            .find(|field| field.rust_name == *selected)
        else {
            return Err(sqlx::Error::Protocol(format!(
                "projection field metadata is missing for {}.{selected}",
                metadata.entity_name
            )));
        };
        db.ensure_repository_readable_field(
            None,
            metadata.entity_name,
            field.api_name,
            field.read_policy,
            None,
        )
        .await
        .map_err(crate::graphql::errors::sqlx_error_from_public)?;
    }
    let visibility = db
        .projection_read_visibility::<P>(view.authority)
        .await
        .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
    if visibility.requires_residual_checks() {
        return Err(residual_visibility_refused(
            "projection reads are denied when an application row policy requires a full entity; use complete SQL visibility or explicit unrestricted visibility",
        ));
    }
    Ok(visibility)
}

/// Backend-neutral repository query for one macro-generated projection DTO.
pub struct ProjectionQuery<'a, P, B: OrmBackend = DefaultBackend>
where
    P: ReadProjection<B>,
{
    db: &'a crate::db::Database<B>,
    auth: Option<DbAuthContext>,
    state: ProjectionQueryState<P, B>,
}

impl<'a, P, B> ProjectionQuery<'a, P, B>
where
    B: OrmBackend,
    P: ReadProjection<B>,
{
    /// Start a read of projection `P` through `db` with no filter, ordering, limit or
    /// authorization context.
    pub fn new(db: &'a crate::db::Database<B>) -> Self {
        Self {
            db,
            auth: None,
            state: ProjectionQueryState::new(),
        }
    }

    /// Apply backend-neutral transaction-style database auth to this read.
    pub fn with_auth(mut self, auth: Option<&DbAuthContext>) -> Self {
        self.auth = auth.cloned();
        self
    }

    /// Add a filter. Repeated calls combine with `AND`. An invalid filter, or one that
    /// needs full-entity in-memory evaluation, is not reported here: the fetch fails.
    pub fn filter(mut self, filter: P::Filter) -> Self {
        self.state = self.state.filter(filter);
        self
    }

    /// Add an ordering term. Calls compose in call order and an invalid ordering
    /// fails the fetch. With none, the entity's default sort applies.
    pub fn order_by(mut self, order: P::Order) -> Self {
        self.state = self.state.order_by(order);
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
        K: DatabaseOrderField<OrderBy = P::Order>,
    {
        for (field, direction) in fields {
            self = self.order_by(field.order(direction));
        }
        self
    }

    /// Read at most `limit` rows, exactly. A limit above the database's
    /// maximum page limit fails with `PAGE_LIMIT_EXCEEDED` instead of being
    /// reduced. Without a limit, `fetch_all` reads at most the maximum and
    /// fails with `PAGE_LIMIT_EXCEEDED` when more rows match.
    pub fn limit(mut self, limit: i64) -> Self {
        self.state = self.state.limit(limit);
        self
    }

    /// Override the database's maximum page limit for this read only.
    ///
    /// Trusted internal reads that carry their own bound use this instead of
    /// raising the maximum for every caller of the database. The read stays
    /// bounded: a `limit` above `maximum` still fails with
    /// `PAGE_LIMIT_EXCEEDED`, and an unlimited `fetch_all` fails closed when
    /// more than `maximum` rows match. Never pass a value a client chose
    /// without validating it first. A negative `maximum` is treated as `0`.
    pub fn with_max_limit(mut self, maximum: i64) -> Self {
        self.state = self.state.with_max_limit(maximum);
        self
    }

    #[doc(hidden)]
    pub fn __where_primary_key(mut self, values: Vec<SqlValue>) -> Self {
        self.state = self
            .state
            .where_columns(<P::Entity as DatabaseEntity>::PRIMARY_KEYS, values);
        self
    }

    #[doc(hidden)]
    pub fn __where_unique(mut self, index: usize, value: SqlValue) -> Self {
        let column = P::UNIQUE_COLUMNS
            .get(index)
            .expect("macro-generated projection unique-column index");
        self.state = self.state.where_columns(&[column], vec![value]);
        self
    }

    /// Fetch every matching row. With [`Self::limit`] set, at most that many rows are
    /// read; without it, more matching rows than the database's maximum page limit
    /// fail with `PAGE_LIMIT_EXCEEDED`, and a limit above that maximum fails the same
    /// way.
    /// The read is checked first: the caller needs read access to the entity and to
    /// every projected field, and the entity's SQL read visibility is added to the
    /// filter. A row policy that needs the full entity cannot be evaluated on a
    /// projection, so the read is refused in that case instead of returning
    /// unchecked rows.
    pub async fn fetch_all(self) -> crate::Result<Vec<P>> {
        let visibility =
            ensure_projection_access::<P, B>(super::super::core::PolicyView::of(self.db)).await?;
        self.state.validate()?;
        let bound = self
            .state
            .bound(self.db.pagination_config(), ProjectionRead::All)?;
        let rendered = self.state.render(
            bound,
            self.state
                .checked_filter(visibility.predicate_expression().is_some())?,
            visibility.predicate_expression().as_ref(),
        );
        let rows = B::fetch_rows_with_auth(
            self.db.pool(),
            &rendered.sql,
            &rendered.values,
            self.auth.as_ref(),
        )
        .await?;
        self.db.observe_read(&rendered.sql, rows.len());
        bound.check_overflow(rows.len())?;
        ProjectionQueryState::<P, B>::decode(rows)
    }

    /// Fetch the first matching row in sort order, or `None`. Reads at most one row and
    /// applies the same access and visibility checks as [`Self::fetch_all`].
    pub async fn fetch_first(self) -> crate::Result<Option<P>> {
        let visibility =
            ensure_projection_access::<P, B>(super::super::core::PolicyView::of(self.db)).await?;
        self.state.validate()?;
        let bound = self
            .state
            .bound(self.db.pagination_config(), ProjectionRead::First)?;
        let rendered = self.state.render(
            bound,
            self.state
                .checked_filter(visibility.predicate_expression().is_some())?,
            visibility.predicate_expression().as_ref(),
        );
        let rows = B::fetch_rows_with_auth(
            self.db.pool(),
            &rendered.sql,
            &rendered.values,
            self.auth.as_ref(),
        )
        .await?;
        self.db.observe_read(&rendered.sql, rows.len());
        Ok(ProjectionQueryState::<P, B>::decode(rows)?
            .into_iter()
            .next())
    }

    /// Fetch the one matching row, or `None` when none match. It reads up to two rows,
    /// ignoring [`Self::limit`] and the maximum page limit, and fails with a protocol
    /// error when more than one matches. It applies the same access and visibility
    /// checks as [`Self::fetch_all`].
    pub async fn fetch_optional_one(self) -> crate::Result<Option<P>> {
        let visibility =
            ensure_projection_access::<P, B>(super::super::core::PolicyView::of(self.db)).await?;
        self.state.validate()?;
        let bound = self
            .state
            .bound(self.db.pagination_config(), ProjectionRead::OptionalOne)?;
        let rendered = self.state.render(
            bound,
            self.state
                .checked_filter(visibility.predicate_expression().is_some())?,
            visibility.predicate_expression().as_ref(),
        );
        let rows = B::fetch_rows_with_auth(
            self.db.pool(),
            &rendered.sql,
            &rendered.values,
            self.auth.as_ref(),
        )
        .await?;
        self.db.observe_read(&rendered.sql, rows.len());
        let mut values = ProjectionQueryState::<P, B>::decode(rows)?;
        if values.len() > 1 {
            return Err(sqlx::Error::Protocol(
                "projection optional-one query matched more than one row".to_string(),
            ));
        }
        Ok(values.pop())
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
/// Transaction-bound backend-neutral query for one projection DTO.
pub struct TransactionProjectionQuery<'ctx, 'tx, P, B: WriteBackend>
where
    P: ReadProjection<B>,
{
    context: &'ctx mut MutationContext<'tx, B>,
    state: ProjectionQueryState<P, B>,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl<'ctx, 'tx, P, B> TransactionProjectionQuery<'ctx, 'tx, P, B>
where
    B: WriteBackend,
    P: ReadProjection<B>,
{
    pub(crate) fn new(context: &'ctx mut MutationContext<'tx, B>) -> Self {
        Self {
            context,
            state: ProjectionQueryState::new(),
        }
    }

    /// Add a filter. Repeated calls combine with `AND`. An invalid filter, or one that
    /// needs full-entity in-memory evaluation, is not reported here: the fetch fails.
    pub fn filter(mut self, filter: P::Filter) -> Self {
        self.state = self.state.filter(filter);
        self
    }

    /// Add an ordering term. Calls compose in call order and an invalid ordering
    /// fails the fetch. With none, the entity's default sort applies.
    pub fn order_by(mut self, order: P::Order) -> Self {
        self.state = self.state.order_by(order);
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
        K: DatabaseOrderField<OrderBy = P::Order>,
    {
        for (field, direction) in fields {
            self = self.order_by(field.order(direction));
        }
        self
    }

    /// Read at most `limit` rows, exactly. A limit above the database's
    /// maximum page limit fails with `PAGE_LIMIT_EXCEEDED` instead of being
    /// reduced. Without a limit, `fetch_all` reads at most the maximum and
    /// fails with `PAGE_LIMIT_EXCEEDED` when more rows match.
    pub fn limit(mut self, limit: i64) -> Self {
        self.state = self.state.limit(limit);
        self
    }

    /// Override the database's maximum page limit for this read only.
    ///
    /// Trusted internal reads that carry their own bound use this instead of
    /// raising the maximum for every caller of the database. The read stays
    /// bounded: a `limit` above `maximum` still fails with
    /// `PAGE_LIMIT_EXCEEDED`, and an unlimited `fetch_all` fails closed when
    /// more than `maximum` rows match. Never pass a value a client chose
    /// without validating it first. A negative `maximum` is treated as `0`.
    pub fn with_max_limit(mut self, maximum: i64) -> Self {
        self.state = self.state.with_max_limit(maximum);
        self
    }

    #[doc(hidden)]
    pub fn __where_primary_key(mut self, values: Vec<SqlValue>) -> Self {
        self.state = self
            .state
            .where_columns(<P::Entity as DatabaseEntity>::PRIMARY_KEYS, values);
        self
    }

    #[doc(hidden)]
    pub fn __where_unique(mut self, index: usize, value: SqlValue) -> Self {
        let column = P::UNIQUE_COLUMNS
            .get(index)
            .expect("macro-generated projection unique-column index");
        self.state = self.state.where_columns(&[column], vec![value]);
        self
    }

    async fn fetch(self, read: ProjectionRead) -> crate::Result<Vec<P>> {
        let policy = self.context.__policy();
        let visibility = ensure_projection_access::<P, B>(policy.view()).await?;
        self.state.validate()?;
        let bound = self
            .state
            .bound(self.context.policy_database().pagination_config(), read)?;
        let rendered = self.state.render(
            bound,
            self.state
                .checked_filter(visibility.predicate_expression().is_some())?,
            visibility.predicate_expression().as_ref(),
        );
        let rows = self
            .context
            .fetch_read_rows(&rendered.sql, &rendered.values)
            .await?;
        self.context
            .policy_database()
            .observe_read(&rendered.sql, rows.len());
        bound.check_overflow(rows.len())?;
        ProjectionQueryState::<P, B>::decode(rows)
    }

    /// Fetch every matching row inside the transaction. With a limit set, at most that
    /// many rows are read; without one, more matching rows than the database's maximum
    /// page limit fail with `PAGE_LIMIT_EXCEEDED`, and a limit above that maximum fails
    /// the same way. Access, field and visibility checks are the same as for
    /// [`ProjectionQuery::fetch_all`].
    pub async fn fetch_all(self) -> crate::Result<Vec<P>> {
        self.fetch(ProjectionRead::All).await
    }

    /// Fetch the first matching row inside the transaction, or `None`. Reads at most
    /// one row; checks are the same as for [`ProjectionQuery::fetch_all`].
    pub async fn fetch_first(self) -> crate::Result<Option<P>> {
        Ok(self.fetch(ProjectionRead::First).await?.into_iter().next())
    }

    /// Fetch the one matching row inside the transaction, or `None`. It reads up to two
    /// rows, ignoring the limit and the maximum page limit, and fails with a protocol
    /// error when more than one matches; checks are the same as for
    /// [`ProjectionQuery::fetch_all`].
    pub async fn fetch_optional_one(self) -> crate::Result<Option<P>> {
        let mut values = self.fetch(ProjectionRead::OptionalOne).await?;
        if values.len() > 1 {
            return Err(sqlx::Error::Protocol(
                "projection optional-one query matched more than one row".to_string(),
            ));
        }
        Ok(values.pop())
    }
}
