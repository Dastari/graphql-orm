use super::super::core::SqlValue;
use super::super::dialect::{DatabaseBackend, SqlDialect};
use super::super::{DefaultBackend, OrmBackend};
use super::aggregate::{AggregateFunction, AggregateQuery};
use super::expressions::{
    FilterExpression, RenderedQuery, SelectQuery, SortExpression, entity_sort_orders_by_column,
};
use super::filter_sql::{
    bind_count_mismatch, binds_pair_up, ensure_composable_sort, ensure_composable_sql,
    filter_expression_from_raw_parts, render_filter_expression, split_filter_binds,
};
use super::pagination::{PageInput, PaginationConfig, PaginationRequest};
use super::render::{SelectLock, render_select_query_parts};
use super::traits::{
    DatabaseEntity, DatabaseFilter, DatabaseOrderBy, DatabaseOrderField, DatabaseSchema,
    FromSqlRow, OrderDirection, invalid_filter_input,
};
use std::marker::PhantomData;
use std::sync::Arc;

type EntityMatcher<T> = Arc<
    dyn Fn(&T, super::super::CalendarDate, Option<super::super::PolicyClock>) -> crate::Result<bool>
        + Send
        + Sync,
>;
type ClockFilterFn =
    Arc<dyn Fn(super::super::PolicyClock) -> (Vec<String>, Vec<SqlValue>) + Send + Sync>;

/// A typed query builder for entity `T` on backend `B`.
///
/// Use the builder methods to keep trusted SQL fragments paired with their
/// bind values and to apply ordering or pagination before fetching rows.
pub struct EntityQuery<T, B: OrmBackend = DefaultBackend> {
    /// Caller-supplied SQL predicates, combined with `AND`.
    pub where_clauses: Vec<String>,
    /// Bind values for the caller's predicates, in clause and placeholder order.
    pub values: Vec<SqlValue>,
    /// Caller-supplied SQL ordering terms, in precedence order.
    pub order_clauses: Vec<String>,
    pub(crate) order_values: Vec<Vec<SqlValue>>,
    /// Optional offset and limit for the query.
    pub page: Option<PageInput>,
    pub(super) entity_matchers: Vec<EntityMatcher<T>>,
    pub(super) filter_is_valid: bool,
    /// Whether every clause was added with exactly the bind values its
    /// placeholders take. If one was not, the flat lists no longer pair up
    /// clause by clause, even where their totals happen to agree.
    pub(super) binds_paired: bool,
    /// The read policies attached to this query, each expression with its
    /// own bind values. They are kept apart from the caller's
    /// `where_clauses` and `values`, which are public and flat, and are
    /// composed with them only when a statement is rendered: nothing the
    /// caller does to its own lists can move a policy's binds.
    pub(super) policies: Vec<FilterExpression>,
    /// Whether a filter or ordering added to this query carries a read
    /// policy inside its own SQL: a generated related-row filter or
    /// relation-count ordering embeds its target's policy and binds in the
    /// clause. Such a query is checked as one with a policy attached.
    pub(super) carries_policy: bool,
    pub(crate) keyset_filter_identities: Vec<String>,
    /// Per-read maximum of this query's keyset and scan pages.
    pub(crate) max_limit: Option<i64>,
    /// Server-supplied request clock bound for derived scalar filters, ordering,
    /// and cursor-pinned pagination.
    pub(crate) policy_clock: Option<super::super::PolicyClock>,
    /// Deferred clock-dependent filters rendered once the query's `policy_clock`
    /// is resolved (allowing `fetch_authorized_page` to rebind to a verified
    /// cursor-pinned clock before SQL is generated).
    pub(super) clock_filters: Vec<ClockFilterFn>,
    /// True when a clock-dependent filter/order was added through an API that
    /// could not defer rendering and no `PolicyClock` was available.
    pub(super) missing_policy_clock: bool,
    /// True when a clock-dependent filter/order was already eagerly rendered
    /// into `where_clauses`/`order_clauses` using `policy_clock`, so later
    /// cursor-clock rebinding cannot silently change it.
    pub(super) eager_clock_bound: bool,
    /// True when two conflicting `PolicyClock` values were supplied to the same
    /// query.
    pub(super) clock_conflict: bool,
    /// True when any derived-scalar filter or order term was added to this query.
    pub(super) has_derived_terms: bool,
    /// Optional server-authored host binding for `goms2` scan cursors.
    pub(crate) scan_cursor_binding: Option<super::super::ScanCursorBinding>,
    _marker: PhantomData<(T, B)>,
}

impl<T, B: OrmBackend> Clone for EntityQuery<T, B> {
    fn clone(&self) -> Self {
        Self {
            where_clauses: self.where_clauses.clone(),
            values: self.values.clone(),
            order_clauses: self.order_clauses.clone(),
            order_values: self.order_values.clone(),
            page: self.page.clone(),
            entity_matchers: self.entity_matchers.clone(),
            filter_is_valid: self.filter_is_valid,
            binds_paired: self.binds_paired,
            policies: self.policies.clone(),
            carries_policy: self.carries_policy,
            keyset_filter_identities: self.keyset_filter_identities.clone(),
            max_limit: self.max_limit,
            policy_clock: self.policy_clock,
            clock_filters: self.clock_filters.clone(),
            missing_policy_clock: self.missing_policy_clock,
            eager_clock_bound: self.eager_clock_bound,
            clock_conflict: self.clock_conflict,
            has_derived_terms: self.has_derived_terms,
            scan_cursor_binding: self.scan_cursor_binding.clone(),
            _marker: PhantomData,
        }
    }
}

impl<T, B> EntityQuery<T, B>
where
    B: OrmBackend,
    T: DatabaseEntity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    /// Start an empty query over `T`: no filter, ordering or page.
    #[expect(
        clippy::new_without_default,
        reason = "preserve the existing explicit constructor API"
    )]
    pub fn new() -> Self {
        Self {
            where_clauses: Vec::new(),
            values: Vec::new(),
            order_clauses: Vec::new(),
            order_values: Vec::new(),
            page: None,
            entity_matchers: Vec::new(),
            filter_is_valid: true,
            binds_paired: true,
            policies: Vec::new(),
            carries_policy: false,
            keyset_filter_identities: Vec::new(),
            max_limit: None,
            policy_clock: None,
            clock_filters: Vec::new(),
            missing_policy_clock: false,
            eager_clock_bound: false,
            clock_conflict: false,
            has_derived_terms: false,
            scan_cursor_binding: None,
            _marker: PhantomData,
        }
    }

    /// Bind a server-supplied [`super::super::PolicyClock`] to this query for derived
    /// scalar predicates, ordering, and keyset cursor pinning.
    ///
    /// Calling this with two different clocks on the same query marks the query
    /// conflicted and refuses execution with `AUTHORIZATION_MISCONFIGURED`.
    pub fn with_policy_clock(mut self, clock: super::super::PolicyClock) -> Self {
        self.record_policy_clock(clock);
        self
    }

    /// Attach a server-authored [`super::super::ScanCursorBinding`] for `goms2` scan
    /// cursors issued or opened by
    /// [`EntityQuery::fetch_authorized_scan`].
    pub fn with_scan_cursor_binding(
        mut self,
        binding: impl Into<super::super::ScanCursorBinding>,
    ) -> Self {
        self.scan_cursor_binding = Some(binding.into());
        self
    }

    pub(crate) fn record_policy_clock(&mut self, clock: super::super::PolicyClock) {
        if let Some(existing) = self.policy_clock {
            if existing != clock {
                self.clock_conflict = true;
            }
        } else {
            self.policy_clock = Some(clock);
        }
    }

    pub(crate) fn has_clock_conflict(&self) -> bool {
        self.clock_conflict
    }

    /// Apply a verified server-sealed cursor clock to this query (used by
    /// `fetch_authorized_page` / `fetch_authorized_page_with_clock`).
    ///
    /// Refuses execution if the query already recorded a clock conflict or
    /// eagerly rendered clock-dependent SQL under a different clock.
    pub(crate) fn apply_verified_policy_clock(
        &mut self,
        clock: super::super::PolicyClock,
    ) -> async_graphql::Result<()> {
        if self.clock_conflict || (self.eager_clock_bound && self.policy_clock != Some(clock)) {
            return Err(crate::graphql::errors::OrmPublicError::new(
                crate::graphql::errors::OrmErrorCode::AuthorizationMisconfigured,
            )
            .into_graphql_error());
        }
        self.policy_clock = Some(clock);
        Ok(())
    }

    pub(crate) fn requires_policy_clock(&self) -> bool {
        self.missing_policy_clock || self.eager_clock_bound || !self.clock_filters.is_empty()
    }

    pub(crate) fn has_explicit_order(&self) -> bool {
        !self.order_clauses.is_empty()
    }

    /// Add `conditions` with the bind `values` their placeholders take,
    /// noting whether they pair up where they are added.
    fn pair(&mut self, conditions: Vec<String>, values: Vec<SqlValue>) {
        self.binds_paired &= binds_pair_up(B::DIALECT, &conditions, values.len());
        self.where_clauses.extend(conditions);
        self.values.extend(values);
    }

    /// Attach a read policy's expression, with its own bind values. It is
    /// composed with the caller's clauses when a statement is rendered.
    pub(crate) fn attach_policy(&mut self, policy: FilterExpression) {
        self.policies.push(policy);
    }

    /// The filter of every statement built from this query.
    ///
    /// With no read policy attached, and none carried inside a related-row
    /// filter or relation-count ordering, the caller's clauses and values
    /// are passed through as written. Otherwise the caller's state is validated
    /// on its own first: every clause was added with exactly its values,
    /// the placeholders in total equal the values, and no clause holds a
    /// placeholder the statement does not number itself. Otherwise the
    /// statement is refused with `AUTHORIZATION_MISCONFIGURED`. The
    /// policies follow, each with the bind values it was built with.
    pub(crate) fn checked_filter(&self) -> crate::Result<Option<FilterExpression>> {
        if self.clock_conflict {
            return Err(super::super::policy_clock::conflicting_policy_clock_sqlx_error());
        }
        if self.missing_policy_clock {
            return Err(super::super::policy_clock::missing_policy_clock_sqlx_error());
        }
        let clock = if !self.clock_filters.is_empty() {
            Some(
                self.policy_clock
                    .ok_or_else(super::super::policy_clock::missing_policy_clock_sqlx_error)?,
            )
        } else {
            None
        };
        let mut where_clauses = self.where_clauses.clone();
        let mut values = self.values.clone();
        let mut binds_paired = self.binds_paired;
        if let Some(clock) = clock {
            for render in &self.clock_filters {
                let (conds, vals) = render(clock);
                binds_paired &= binds_pair_up(B::DIALECT, &conds, vals.len());
                where_clauses.extend(conds);
                values.extend(vals);
            }
        }
        if B::DIALECT == DatabaseBackend::Mssql && self.has_derived_terms {
            let mut total_binds = values
                .len()
                .saturating_add(self.order_values.iter().map(Vec::len).sum::<usize>());
            for policy in &self.policies {
                let mut policy_values = Vec::new();
                let mut next_index = 1usize;
                let _ = render_filter_expression(
                    B::DIALECT,
                    policy,
                    &mut next_index,
                    &mut policy_values,
                );
                total_binds = total_binds.saturating_add(policy_values.len());
            }
            if total_binds > B::DIALECT.max_statement_binds() {
                return Err(crate::graphql::errors::sqlx_error_from_public(
                    crate::graphql::errors::OrmPublicError::new(
                        crate::graphql::errors::OrmErrorCode::InvalidInput,
                    )
                    .with_internal("query exceeds SQL Server bind parameter limit"),
                ));
            }
        }
        if self.policies.is_empty() && !self.carries_policy {
            return Ok(filter_expression_from_raw_parts(
                B::DIALECT,
                &where_clauses,
                &values,
            ));
        }
        if !binds_paired {
            return Err(bind_count_mismatch());
        }
        for clause in &where_clauses {
            ensure_composable_sql(B::DIALECT, clause)?;
        }
        // Ordering terms are numbered in the same statement, and a
        // relation-count term carries a policy of its own.
        for (index, clause) in self.order_clauses.iter().enumerate() {
            let binds = self.order_values.get(index).map_or(0, Vec::len);
            ensure_composable_sort(B::DIALECT, clause, binds)?;
        }
        let caller = split_filter_binds(B::DIALECT, &where_clauses, &values)?;
        let mut filters = match caller {
            Some(FilterExpression::And(clauses)) => clauses,
            Some(clause) => vec![clause],
            None => Vec::new(),
        };
        filters.extend(self.policies.iter().cloned());
        Ok(if filters.len() == 1 {
            filters.pop()
        } else {
            Some(FilterExpression::And(filters))
        })
    }

    /// Add a clause with one placeholder and its bind value. Where a read
    /// policy is attached to the query, a clause whose placeholders and
    /// values differ in number, or that holds a placeholder the statement
    /// does not number itself, makes the query fail with
    /// `AUTHORIZATION_MISCONFIGURED` when it is rendered.
    pub fn where_clause(mut self, clause: &str, value: SqlValue) -> Self {
        self.pair(vec![clause.to_string()], vec![value]);
        self
    }

    /// Add a clause with the bind values its placeholders take, in order.
    /// Where a read policy is attached to the query, a clause whose
    /// placeholders and values differ in number, or that holds a
    /// placeholder the statement does not number itself (on SQLite `?NNN`,
    /// `:name`, `@name` or `$name`), makes the query fail with
    /// `AUTHORIZATION_MISCONFIGURED` when it is rendered. Write the
    /// anonymous `?`.
    pub fn where_values(mut self, clause: &str, values: Vec<SqlValue>) -> Self {
        self.pair(vec![clause.to_string()], values);
        self
    }

    /// Add a typed filter. Its SQL conditions combine with the query's other
    /// conditions using `AND`. A filter that is invalid makes the fetch fail rather than
    /// this call. Only SQL conditions are added: a filter whose predicates cannot be
    /// fully expressed in SQL needs [`Self::filter_with_entity_matching`].
    pub fn filter<F>(mut self, filter: &F) -> Self
    where
        F: DatabaseFilter,
    {
        self.filter_is_valid &= filter.validate_without_clock().is_ok();
        if let Some(identity) = filter.keyset_filter_identity() {
            self.keyset_filter_identities.push(identity);
        }
        self.carries_policy |= filter.has_request_authorized_predicates();
        self.has_derived_terms |= filter.has_derived_filters();
        if let Some(clock) = filter.policy_clock() {
            self.record_policy_clock(clock);
        }
        if filter.requires_policy_clock() {
            if let Some(clock) = self.policy_clock {
                let (conds, values) = filter.to_sql_conditions_at_clock(clock);
                self.pair(conds, values);
                self.eager_clock_bound = true;
            } else {
                self.missing_policy_clock = true;
            }
        } else {
            let (conds, values) = filter.to_sql_conditions();
            self.pair(conds, values);
        }
        self
    }

    /// Add a typed filter like [`Self::filter`], and also re-check each fetched entity
    /// in memory for the parts of the filter that SQL cannot express. SQL narrows the
    /// rows first; the in-memory matcher then runs on what was fetched.
    pub fn filter_with_entity_matching<F>(self, filter: &F) -> Self
    where
        F: DatabaseFilter + Clone + Send + Sync + 'static,
    {
        self.add_entity_filter(filter, false)
    }

    pub(crate) fn filter_for_search<F>(self, filter: &F) -> Self
    where
        F: DatabaseFilter + Clone + Send + Sync + 'static,
    {
        self.add_entity_filter(filter, true)
    }

    fn add_entity_filter<F>(mut self, filter: &F, for_search: bool) -> Self
    where
        F: DatabaseFilter + Clone + Send + Sync + 'static,
    {
        self.filter_is_valid &= filter.validate_without_clock().is_ok();
        if let Some(identity) = filter.keyset_filter_identity() {
            self.keyset_filter_identities.push(identity);
        }
        self.carries_policy |= filter.has_request_authorized_predicates();
        self.has_derived_terms |= filter.has_derived_filters();
        if let Some(clock) = filter.policy_clock() {
            self.record_policy_clock(clock);
        }
        let in_memory = filter.requires_in_memory_filtering(B::DIALECT);
        if filter.requires_policy_clock() {
            let deferred = filter.clone();
            let table = B::DIALECT.render_identifier_path(T::TABLE_NAME);
            self.clock_filters.push(Arc::new(move |clock| {
                if for_search {
                    deferred.to_sql_search_conditions_at_clock(B::DIALECT, &table, clock)
                } else if in_memory {
                    deferred.to_sql_prefilter_conditions_at_clock(B::DIALECT, clock)
                } else {
                    deferred.to_sql_conditions_at_clock(clock)
                }
            }));
        } else {
            let (conditions, values) = if for_search {
                let table = B::DIALECT.render_identifier_path(T::TABLE_NAME);
                filter.to_sql_search_conditions(B::DIALECT, &table)
            } else if in_memory {
                filter.to_sql_prefilter_conditions(B::DIALECT)
            } else {
                filter.to_sql_conditions()
            };
            self.pair(conditions, values);
        }
        if in_memory {
            let filter = filter.clone();
            self.entity_matchers
                .push(Arc::new(move |entity, calendar_today, clock| {
                    filter.matches_entity_at_clock(entity, calendar_today, clock)
                }));
        }
        self
    }

    /// Add an ordering term. Terms apply in call order, so the first is the primary sort
    /// key. An invalid ordering makes the fetch fail rather than this call.
    pub fn order_by<O>(mut self, order: &O) -> Self
    where
        O: DatabaseOrderBy,
    {
        self.filter_is_valid &= order.validate_order().is_ok();
        self.carries_policy |= order.requires_context();
        self.has_derived_terms |= order.has_derived_orders();
        if order.requires_policy_clock() {
            if let Some(clock) = self.policy_clock {
                if let Some(sort) = order.to_sort_expression_at_clock(clock) {
                    self.order_clauses.push(sort.clause);
                    self.order_values.push(sort.values);
                }
                self.eager_clock_bound = true;
            } else {
                self.missing_policy_clock = true;
            }
        } else if let Some(sort) = order.to_sort_expression() {
            self.order_clauses.push(sort.clause);
            self.order_values.push(sort.values);
        }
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
        K: DatabaseOrderField,
    {
        for (field, direction) in fields {
            self = self.order_by(&field.order(direction));
        }
        self
    }

    /// Apply an order input while resolving any entity-owned bind parameters
    /// from the trusted GraphQL server context.
    pub fn order_by_with_context<O>(
        mut self,
        order: &O,
        ctx: &async_graphql::Context<'_>,
    ) -> async_graphql::Result<Self>
    where
        O: DatabaseOrderBy,
    {
        order
            .validate_order()
            .map_err(crate::graphql::errors::graphql_error_from_sqlx)?;
        // A relation-count ordering carries its target's read policy and
        // binds in the term: the query is checked as a policed one.
        self.carries_policy |= order.requires_context();
        self.has_derived_terms |= order.has_derived_orders();
        if order.requires_policy_clock() {
            let clock = super::super::require_policy_clock(ctx)?;
            self.record_policy_clock(clock);
            self.eager_clock_bound = true;
        }
        if let Some(sort) = order.to_sort_expression_with_context(ctx)? {
            self.order_clauses.push(sort.clause);
            self.order_values.push(sort.values);
        }
        Ok(self)
    }

    /// Append the entity's declared default sort (`T::DEFAULT_SORT`) as the next ordering
    /// term.
    pub fn default_order(mut self) -> Self {
        self.order_clauses.push(T::DEFAULT_SORT.to_string());
        self.order_values.push(Vec::new());
        self
    }

    /// Read the offset/limit page `page`.
    ///
    /// Every trusted read of the page (`fetch_all`, `fetch_all_with_auth`,
    /// `fetch_all_on`, `fetch_one`, `fetch_one_with_auth`, `fetch_one_on`,
    /// `fetch_connection`,
    /// `fetch_connection_with_auth`, `fetch_connection_selected_with_auth`)
    /// honours `page.limit` exactly, or fails with
    /// `PAGE_LIMIT_EXCEEDED` when the limit is above the maximum page limit
    /// (or this query's [`Self::with_max_limit`]); it never reduces the limit.
    /// A connection read (`fetch_connection*`) also treats `page.offset` as a
    /// client offset and refuses one above the provider's maximum page offset
    /// (`DatabaseBuilder::max_page_offset`, 10,000 by default on a
    /// `Database`) with `PAGE_LIMIT_EXCEEDED`.
    /// An omitted limit uses the default limit on a connection read; a
    /// `fetch_all*` read without one reads every row. To apply GraphQL client page
    /// semantics to a client-supplied page, resolve it first with
    /// [`ClientPaginationConfig::resolve_client_page`](super::pagination::ClientPaginationConfig::resolve_client_page) and paginate with the
    /// result.
    pub fn paginate(mut self, page: &PageInput) -> Self {
        self.page = Some(page.clone());
        self
    }

    /// Override the database's maximum page limit for this query's
    /// connection, keyset and authorized-scan pages (`fetch_connection*`,
    /// `fetch_authorized_keyset*`, `fetch_authorized_scan`).
    ///
    /// Trusted Rust code that pages through a set, or reads `bound + 1` rows
    /// to detect an overflow, uses this to ask for more rows a page than
    /// GraphQL clients may. The page is still bounded by `maximum`. Never
    /// pass a value a client chose without validating it first. A negative
    /// `maximum` is treated as `0`.
    pub fn with_max_limit(mut self, maximum: i64) -> Self {
        self.max_limit = Some(maximum.max(0));
        self
    }

    pub(super) fn build_sorts(&self) -> Vec<SortExpression> {
        let mut sorts = self
            .order_clauses
            .iter()
            .enumerate()
            .map(|(index, clause)| SortExpression {
                clause: clause.clone(),
                values: self.order_values.get(index).cloned().unwrap_or_default(),
            })
            .collect::<Vec<_>>();
        for primary_key in T::PRIMARY_KEYS {
            if !sorts.iter().any(|sort| {
                entity_sort_orders_by_column::<T>(B::DIALECT, &sort.clause, primary_key)
            }) {
                sorts.push(SortExpression::unbound(format!(
                    "{} ASC",
                    B::DIALECT.render_identifier_path(primary_key)
                )));
            }
        }
        sorts
    }

    pub(super) fn resolve_query_pagination(
        &self,
        pagination_config: PaginationConfig,
        apply_default_limit: bool,
    ) -> Option<PaginationRequest> {
        let page = pagination_config.resolve_page(self.page.as_ref(), apply_default_limit);
        if self.requires_in_memory_filtering() {
            None
        } else if page.limit.is_some() || page.offset > 0 {
            Some(page)
        } else {
            None
        }
    }

    pub(super) fn render_select_with_config(
        &self,
        pagination_config: PaginationConfig,
        apply_default_limit: bool,
    ) -> crate::Result<RenderedQuery> {
        let filter = self.validated_filter()?;
        let sorts = self.build_sorts();
        let pagination = self.resolve_query_pagination(pagination_config, apply_default_limit);
        Ok(render_select_query_parts(
            B::DIALECT,
            T::TABLE_NAME,
            T::column_names(),
            filter.as_ref(),
            &sorts,
            pagination.as_ref(),
            false,
            SelectLock::None,
        ))
    }

    pub(super) fn build_select_query_with_config(
        &self,
        pagination_config: PaginationConfig,
        apply_default_limit: bool,
    ) -> crate::Result<SelectQuery> {
        let filter = self.validated_filter()?;
        let sorts = self.build_sorts();
        let pagination = self.resolve_query_pagination(pagination_config, apply_default_limit);
        Ok(SelectQuery {
            table: T::TABLE_NAME,
            columns: T::column_names()
                .iter()
                .map(|column| (*column).to_string())
                .collect(),
            filter,
            sorts,
            pagination,
            count_only: false,
        })
    }

    pub(super) fn build_select_query(&self) -> crate::Result<SelectQuery> {
        self.build_select_query_with_config(PaginationConfig::default(), false)
    }

    pub(super) fn validated_filter(&self) -> crate::Result<Option<FilterExpression>> {
        if !self.filter_is_valid {
            return Err(invalid_filter_input());
        }
        // A statement that composes a read policy numbers its placeholders
        // across the caller's clauses and the policy's: refuse it unless
        // the caller's clauses and values pair up.
        self.checked_filter()
    }

    pub(crate) fn ensure_filter_valid(&self) -> crate::Result<()> {
        self.validated_filter().map(|_| ())
    }

    fn aggregate_column_sql(column: &str) -> crate::Result<String>
    where
        T: DatabaseSchema,
    {
        let column_def = T::columns()
            .iter()
            .find(|definition| definition.name == column || definition.rust_name == column)
            .ok_or_else(|| sqlx::Error::ColumnNotFound(column.to_string()))?;
        Ok(B::DIALECT.quote_identifier_path(column_def.name))
    }

    pub(super) fn build_aggregate_query(
        &self,
        function: AggregateFunction,
        column: Option<&str>,
    ) -> crate::Result<AggregateQuery>
    where
        T: DatabaseSchema,
    {
        let filter = self.validated_filter()?;
        if self.requires_in_memory_filtering() {
            return Err(sqlx::Error::Protocol(
                "aggregate queries require filters that can be rendered to SQL".to_string(),
            ));
        }
        let column = column.map(Self::aggregate_column_sql).transpose()?;
        Ok(AggregateQuery {
            table: T::TABLE_NAME,
            function,
            column,
            filter,
        })
    }

    pub(crate) fn requires_in_memory_filtering(&self) -> bool {
        !self.entity_matchers.is_empty()
    }

    pub(super) fn matches_entity(
        &self,
        entity: &T,
        calendar_today: super::super::CalendarDate,
    ) -> crate::Result<bool> {
        let clock = self.policy_clock;
        self.entity_matchers
            .iter()
            .try_fold(true, |matches, matcher| {
                if matches {
                    matcher(entity, calendar_today, clock)
                } else {
                    Ok(false)
                }
            })
    }

    pub(super) fn apply_in_memory_filtering(
        &self,
        rows: Vec<B::Row>,
        pagination_config: PaginationConfig,
        apply_default_limit: bool,
    ) -> crate::Result<Vec<T>> {
        let mut entities = rows
            .iter()
            .map(T::from_row)
            .collect::<Result<Vec<_>, _>>()?;

        if self.requires_in_memory_filtering() {
            let calendar_today = super::super::CalendarDate::today_utc();
            entities = entities
                .into_iter()
                .filter_map(
                    |entity| match self.matches_entity(&entity, calendar_today) {
                        Ok(true) => Some(Ok(entity)),
                        Ok(false) => None,
                        Err(error) => Some(Err(error)),
                    },
                )
                .collect::<Result<Vec<_>, _>>()?;

            let page = pagination_config.resolve_page(self.page.as_ref(), apply_default_limit);
            if page.limit.is_some() || page.offset > 0 {
                let offset = page.offset.max(0) as usize;
                let limit = page.limit.map(|limit| limit.max(0) as usize);
                let iter = entities.into_iter().skip(offset);
                entities = match limit {
                    Some(limit) => iter.take(limit).collect(),
                    None => iter.collect(),
                };
            }
        }

        Ok(entities)
    }
}
