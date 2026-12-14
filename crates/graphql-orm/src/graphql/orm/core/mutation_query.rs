use super::super::query::{
    DatabaseEntity, DatabaseFilter, DatabaseOrderBy, Entity, EntityQuery, FromSqlRow,
};
use super::super::{DefaultWriteBackend, WriteBackend};
use super::mutation_context::MutationContext;
use super::mutation_types::{TransactionMode, WriteOrigin};
use super::policies::{EntityAccessKind, EntityAccessSurface};
use super::policy_handle::{PolicyView, ensure_repository_row_fields, repository_row_readable};
use super::sql_value::SqlValue;
use crate::graphql::auth::{AuthExt, AuthSubject};

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
/// Policy-aware read inside a [`MutationContext`] transaction.
///
/// It follows the [`RepositoryQuery`](super::super::query::RepositoryQuery) row-bound
/// contract: an explicit [`Self::limit`] is exact or refused with
/// `PAGE_LIMIT_EXCEEDED`, and an unlimited [`Self::fetch_all`] fails closed
/// when more rows than the database's maximum page limit match. When the row
/// policy decides rows in Rust, [`Self::limit`] and [`Self::offset`] count
/// visible rows, as on `RepositoryQuery`.
pub struct MutationQuery<'ctx, 'tx, T, B: WriteBackend = DefaultWriteBackend>
where
    T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    hook_ctx: &'ctx mut MutationContext<'tx, B>,
    scope: ReadScope<'ctx>,
    query: EntityQuery<T, B>,
    limit: Option<i64>,
    offset: i64,
    max_limit: Option<i64>,
    max_scanned_rows: Option<i64>,
    primary_key_cursor: bool,
}

/// The request a transaction-bound read is decided for. Ordinary
/// [`MutationQuery`] reads use the repository surface with no request; a
/// [`PostImageReader`](super::PostImageReader) read uses the request and surface of the write it checks.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
#[derive(Clone, Copy)]
pub(super) struct ReadScope<'a> {
    pub(super) ctx: Option<&'a async_graphql::Context<'a>>,
    pub(super) surface: EntityAccessSurface,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl ReadScope<'_> {
    pub(super) fn repository() -> Self {
        Self {
            ctx: None,
            surface: EntityAccessSurface::Repository,
        }
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl<'ctx, 'tx, T, B> MutationQuery<'ctx, 'tx, T, B>
where
    B: WriteBackend,
    T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    pub(super) fn new(hook_ctx: &'ctx mut MutationContext<'tx, B>) -> Self {
        Self::with_scope(hook_ctx, ReadScope::repository())
    }

    pub(super) fn with_scope(
        hook_ctx: &'ctx mut MutationContext<'tx, B>,
        scope: ReadScope<'ctx>,
    ) -> Self {
        Self {
            hook_ctx,
            scope,
            query: EntityQuery::new(),
            limit: None,
            offset: 0,
            max_limit: None,
            max_scanned_rows: None,
            primary_key_cursor: false,
        }
    }

    pub(in super::super) fn matching_primary_key(
        mut self,
        values: &[SqlValue],
    ) -> crate::Result<Self> {
        if values.len() != T::PRIMARY_KEYS.len() || values.is_empty() {
            return Err(crate::graphql::errors::sqlx_error_from_public(
                crate::graphql::errors::OrmPublicError::with_message(
                    crate::graphql::errors::OrmErrorCode::InvalidInput,
                    "a point read requires every primary-key value in key order",
                ),
            ));
        }
        for (column, value) in T::PRIMARY_KEYS.iter().zip(values) {
            let column = B::DIALECT.render_identifier_path(column);
            self.query = self
                .query
                .where_clause(&format!("{column} = ?"), value.clone());
        }
        Ok(self)
    }

    /// Restrict the read to rows strictly after `values` in ascending
    /// primary-key order.
    ///
    /// Use this for constant-size keyset paging inside a transaction while
    /// preserving entity, row, and field read policies. Omit explicit ordering
    /// calls so the query uses the default ascending primary-key sort;
    /// combining this cursor with [`Self::order_by`], [`Self::order_by_fields`],
    /// or [`Self::default_order`] fails closed at fetch time with
    /// `INVALID_INPUT`.
    ///
    /// # Errors
    ///
    /// Returns `INVALID_INPUT` unless `values` supplies one non-null value per
    /// primary-key column of `T` in declaration order.
    pub fn after_primary_key(mut self, values: &[SqlValue]) -> crate::Result<Self> {
        if values.len() != T::PRIMARY_KEYS.len()
            || values.is_empty()
            || values.iter().any(sql_value_is_null)
        {
            return Err(crate::graphql::errors::sqlx_error_from_public(
                crate::graphql::errors::OrmPublicError::with_message(
                    crate::graphql::errors::OrmErrorCode::InvalidInput,
                    "primary-key paging requires a non-null value for every primary-key column in key order",
                ),
            ));
        }
        let mut branches = Vec::with_capacity(T::PRIMARY_KEYS.len());
        let mut binds = Vec::new();
        for (pivot, (pivot_key, pivot_value)) in
            T::PRIMARY_KEYS.iter().zip(values.iter()).enumerate()
        {
            let mut clauses = Vec::with_capacity(pivot + 1);
            for (eq_key, eq_value) in T::PRIMARY_KEYS[..pivot].iter().zip(values[..pivot].iter()) {
                let col = B::DIALECT.render_identifier_path(eq_key);
                clauses.push(format!("{col} = ?"));
                binds.push(eq_value.clone());
            }
            let pivot_col = B::DIALECT.render_identifier_path(pivot_key);
            clauses.push(format!("{pivot_col} > ?"));
            binds.push(pivot_value.clone());
            if clauses.len() == 1 {
                branches.push(clauses.remove(0));
            } else {
                branches.push(format!("({})", clauses.join(" AND ")));
            }
        }
        let predicate = if branches.len() == 1 {
            branches.remove(0)
        } else {
            format!("({})", branches.join(" OR "))
        };
        self.query = self.query.where_values(&predicate, binds);
        self.primary_key_cursor = true;
        Ok(self)
    }

    /// Add a filter. Every filter and `where` condition on the query must match, so repeated
    /// calls narrow the result.
    pub fn filter<F>(mut self, filter: F) -> Self
    where
        F: DatabaseFilter,
    {
        self.query = self.query.filter(&filter);
        self
    }

    /// Append one ordering term. Terms apply in call order, the first being the primary key.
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
        fields: impl IntoIterator<Item = (K, super::super::OrderDirection)>,
    ) -> Self
    where
        K: super::super::DatabaseOrderField,
    {
        for (field, direction) in fields {
            self = self.order_by(field.order(direction));
        }
        self
    }

    /// Append the entity's declared default sort as an ordering term.
    pub fn default_order(mut self) -> Self {
        self.query = self.query.default_order();
        self
    }

    /// Read at most `limit` rows, exactly. A limit above the database's
    /// maximum page limit fails with `PAGE_LIMIT_EXCEEDED` instead of being
    /// reduced; see [`PaginationConfig::checked_explicit_limit`](super::super::query::PaginationConfig::checked_explicit_limit).
    pub fn limit(mut self, limit: i64) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Override the database's maximum page limit for this read only.
    ///
    /// Trusted internal reads that carry their own bound use this instead of
    /// raising the maximum for every caller of the database. The read stays
    /// bounded: a [`Self::limit`] above `maximum` still fails with
    /// `PAGE_LIMIT_EXCEEDED`, and an unlimited `fetch_all` fails closed when
    /// more than `maximum` rows match. Never pass a value a client chose
    /// without validating it first. A negative `maximum` is treated as `0`.
    pub fn with_max_limit(mut self, maximum: i64) -> Self {
        self.max_limit = Some(maximum.max(0));
        self
    }

    /// Override the row scan budget for this read only; see
    /// [`PaginationConfig::max_scanned_rows`](super::super::query::PaginationConfig::max_scanned_rows).
    /// A negative `budget` is treated as `0`.
    pub fn with_max_scanned_rows(mut self, budget: i64) -> Self {
        self.max_scanned_rows = Some(budget.max(0));
        self
    }

    /// Skip `offset` matching rows, counted over visible rows when the row
    /// policy decides rows in Rust. A negative offset is treated as `0`.
    pub fn offset(mut self, offset: i64) -> Self {
        self.offset = offset.max(0);
        self
    }

    /// Apply `page.limit` with [`Self::limit`] and `page.offset` with
    /// [`Self::offset`].
    ///
    /// The page limit is not clamped. To apply GraphQL page semantics to a
    /// client-supplied page, resolve it first with
    /// [`PaginationConfig::resolve_page`](super::super::query::PaginationConfig::resolve_page).
    pub fn paginate(mut self, page: super::super::query::PageInput) -> Self {
        self.offset = page.offset();
        if let Some(limit) = page.limit {
            self.limit = Some(limit);
        }
        self
    }

    async fn ensure_read_access(
        view: PolicyView<'_, B>,
        scope: ReadScope<'_>,
    ) -> crate::Result<()> {
        let metadata = T::metadata();
        view.db
            .ensure_entity_access_as(
                view.authority,
                scope.ctx,
                metadata.entity_name,
                metadata.read_policy,
                EntityAccessKind::Read,
                scope.surface,
            )
            .await
            // Keep a refusal's public code (#617).
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)
    }

    fn bounded(
        query: EntityQuery<T, B>,
        bound: super::super::query::RepositoryBound,
        offset: i64,
    ) -> EntityQuery<T, B> {
        query.paginate(&super::super::query::PageInput {
            limit: bound.sql_limit(),
            offset: Some(offset),
        })
    }

    /// Read one SQL window and keep its readable rows. Also reports whether
    /// the row check refused any row of the window, and how many rows the
    /// window read.
    async fn fetch_window(
        &mut self,
        bound: super::super::query::RepositoryBound,
        offset: i64,
        byte_budget: Option<&mut usize>,
    ) -> crate::Result<(Vec<T>, bool, usize)> {
        let (rows, read) = if let Some(byte_budget) = byte_budget {
            let rows = self
                .query
                .fetch_candidates_in_transaction(
                    self.hook_ctx,
                    offset,
                    bound.sql_limit(),
                    Some(byte_budget),
                )
                .await?;
            let read = rows.len();
            (rows.into_iter().map(|(row, _)| row).collect(), read)
        } else if self.query.requires_in_memory_filtering() {
            // As on the plain path, every candidate is read and the residual
            // in-memory predicates filter them before the page is sliced; the
            // candidate count is kept for a later rescan's budget.
            let candidates = self
                .query
                .fetch_candidates_in_transaction(self.hook_ctx, 0, None, None)
                .await?;
            let read = candidates.len();
            (
                super::super::query::slice_matching_candidates(
                    candidates,
                    bound.sql_limit(),
                    offset,
                ),
                read,
            )
        } else {
            let rows = Self::bounded(self.query.clone(), bound, offset)
                .fetch_read_query_in_transaction(self.hook_ctx)
                .await?;
            let read = rows.len();
            (rows, read)
        };
        bound.check_overflow(rows.len())?;
        let policy = self.hook_ctx.__policy();
        let database = &policy;
        let mut visible = Vec::with_capacity(rows.len());
        let mut refused = false;
        for row in rows {
            if repository_row_readable::<T, B>(database.view(), self.scope, &row).await? {
                ensure_repository_row_fields::<T, B>(database, self.scope, &row).await?;
                visible.push(row);
            } else {
                refused = true;
            }
        }
        Ok((visible, refused, read))
    }

    /// Serve one read. `take` is how many visible rows a bounded read returns.
    async fn fetch_visible(
        mut self,
        bound: super::super::query::RepositoryBound,
        take: Option<i64>,
        mut byte_budget: Option<&mut usize>,
    ) -> crate::Result<Vec<T>> {
        use super::super::query::{RowCheckMode, VisibleRowScan};
        if self.primary_key_cursor && self.query.has_explicit_order() {
            return Err(crate::graphql::errors::sqlx_error_from_public(
                crate::graphql::errors::OrmPublicError::with_message(
                    crate::graphql::errors::OrmErrorCode::InvalidInput,
                    "primary-key paging cannot be combined with explicit ordering",
                ),
            ));
        }
        // Resolve the read decision once. Its predicate narrows the base query,
        // so the initial SQL window and the scan both carry it.
        let policy = self.hook_ctx.__policy();
        let mode = super::super::query::repository_read_plan_as::<T, B>(
            policy.view(),
            self.scope.ctx,
            self.scope.surface,
            Some(&mut self.query),
        )
        .await?;
        // An empty page needs no read. Authorization, the read decision and
        // the limit are already checked, so a refused read is still refused.
        if take == Some(0) {
            return Ok(Vec::new());
        }
        // Without a residual check, the read is one window, as it always was.
        // The scan budget applies only once a scan is needed.
        let mut budget = self
            .hook_ctx
            .policy_database()
            .pagination_config()
            .with_read_scan_budget(self.max_scanned_rows)
            .max_scanned_rows;
        // A byte-bounded callback may refuse any row, even after a complete
        // SQL decision. Preflight its entire candidate range before decoding
        // or calling row policy. Fixed SQL reads keep the exact window.
        let preflight_scan = byte_budget.is_some()
            && (mode != RowCheckMode::Fixed || self.query.requires_in_memory_filtering());
        if mode != RowCheckMode::Residual && !preflight_scan {
            let (rows, refused, read) = self
                .fetch_window(bound, self.offset, byte_budget.as_deref_mut())
                .await?;
            if !(mode == RowCheckMode::Authoritative && refused && take.is_some()) {
                return Ok(rows);
            }
            // The rescan shares one budget with the window already read.
            budget =
                budget.map(|budget| budget.saturating_sub(i64::try_from(read).unwrap_or(i64::MAX)));
        }

        // One budget covers the whole scan. An unlimited read also keeps its
        // fail-closed maximum, counted before row policy; whichever bound is
        // reached first refuses the read.
        if let Some(remaining) = byte_budget {
            self.query
                .preflight_candidate_scan(self.hook_ctx, budget, remaining)
                .await?;
        }
        let overflow = match (take, bound) {
            (None, super::super::query::RepositoryBound::FailClosed(maximum)) => Some(maximum),
            _ => None,
        };
        let mut scan =
            VisibleRowScan::new(self.offset, take, budget).with_overflow_after_skip(overflow);
        let mut visible = Vec::new();
        while let Some(batch) = if preflight_scan {
            scan.next_size_checked_batch()?
        } else {
            scan.next_batch()?
        } {
            let rows = self
                .query
                .fetch_candidates_in_transaction(
                    self.hook_ctx,
                    batch.offset,
                    Some(batch.fetch),
                    None,
                )
                .await?;
            let fetched = rows.len();
            let mut examined = 0;
            let policy = self.hook_ctx.__policy();
            let database = &policy;
            for (row, matches) in rows.into_iter().take(batch.examine) {
                if !scan.wants_more() {
                    break;
                }
                examined += 1;
                scan.count_candidate(matches)?;
                let readable = matches
                    && repository_row_readable::<T, B>(database.view(), self.scope, &row).await?;
                if scan.record(readable) {
                    ensure_repository_row_fields::<T, B>(database, self.scope, &row).await?;
                    visible.push(row);
                }
            }
            scan.finish_batch(batch, fetched, examined);
        }
        Ok(visible)
    }

    /// Fetch every visible matching row, never a silently truncated subset.
    ///
    /// # Errors
    ///
    /// Returns `PAGE_LIMIT_EXCEEDED` for an explicit limit above the maximum,
    /// when no limit is set and more rows than the maximum match, or when the
    /// row scan budget runs out before the page is complete, plus the usual
    /// safe authorization and backend errors.
    pub async fn fetch_all(self) -> crate::Result<Vec<T>> {
        Self::ensure_read_access(self.hook_ctx.__policy().view(), self.scope).await?;
        let bound = self
            .hook_ctx
            .policy_database()
            .pagination_config()
            .with_read_maximum(self.max_limit)
            .repository_bound(self.limit)?;
        let take = match bound {
            super::super::query::RepositoryBound::Exact(limit) => Some(limit),
            _ => None,
        };
        self.fetch_visible(bound, take, None).await
    }

    /// Fetch a repository page after checking its candidate payload sizes.
    ///
    /// For reads requiring row callbacks or in-memory predicates, preflight all
    /// candidates through the scan ceiling and its look-ahead row, or until
    /// exhaustion. No payload is decoded and no per-row or per-field callback runs if
    /// that range exceeds the byte budget. A row callback can deny any row,
    /// so the preflight can include candidates beyond the returned page.
    ///
    /// The size probes and payload reads share the state-machine snapshot.
    /// The byte limit charges column representations and inline Rust row size.
    ///
    /// # Errors
    ///
    /// Fails closed when the byte budget is exceeded or when the read lacks an
    /// exact row limit, a state-machine transaction, or a supported backend.
    #[doc(hidden)]
    pub async fn fetch_sql_page_with_byte_limit(self, mut maximum: usize) -> crate::Result<Vec<T>> {
        use super::super::query::RepositoryBound;
        use crate::graphql::errors::{OrmErrorCode, OrmPublicError, sqlx_error_from_public};

        let policy = self.hook_ctx.__policy();
        let database = &policy;
        Self::ensure_read_access(database.view(), self.scope).await?;
        let bound = database
            .pagination_config()
            .with_read_maximum(self.max_limit)
            .repository_bound(self.limit)?;
        let RepositoryBound::Exact(limit) = bound else {
            return Err(sqlx_error_from_public(OrmPublicError::new(
                OrmErrorCode::InvalidInput,
            )));
        };
        if self.hook_ctx.transaction_mode() != TransactionMode::StateMachine {
            return Err(sqlx_error_from_public(OrmPublicError::new(
                OrmErrorCode::InvalidInput,
            )));
        }
        self.fetch_visible(bound, Some(limit), Some(&mut maximum))
            .await
    }

    /// Fetch the first visible row after [`Self::offset`].
    pub async fn fetch_one(self) -> crate::Result<Option<T>> {
        Self::ensure_read_access(self.hook_ctx.__policy().view(), self.scope).await?;
        let bound = self
            .hook_ctx
            .policy_database()
            .pagination_config()
            .with_read_maximum(self.max_limit)
            .repository_bound(self.limit)?
            .capped(1);
        let take = match bound {
            super::super::query::RepositoryBound::Exact(limit) => Some(limit.min(1)),
            _ => Some(1),
        };
        Ok(self
            .fetch_visible(bound, take, None)
            .await?
            .into_iter()
            .next())
    }

    /// Count the matching rows the caller may read.
    ///
    /// Entity read access is checked first and the read visibility predicate narrows the
    /// count in SQL.
    ///
    /// # Errors
    ///
    /// Refuses the count when the row policy decides visibility in Rust or the query needs
    /// in-memory filtering, because a database count could then include rows the policy
    /// hides. The error is a safe public refusal.
    pub async fn count(self) -> crate::Result<i64> {
        let metadata = T::metadata();
        self.hook_ctx
            .__policy()
            .ensure_entity_access(
                self.scope.ctx,
                metadata.entity_name,
                metadata.read_policy,
                EntityAccessKind::Read,
                self.scope.surface,
            )
            .await
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
        let policy = self.hook_ctx.__policy();
        let database = &policy;
        let visibility = database
            .read_visibility::<T>(self.scope.ctx, self.scope.surface)
            .await
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
        if visibility.requires_residual_checks()
            || (database.row_policy().is_some() && self.query.requires_in_memory_filtering())
        {
            return Err(super::super::query::residual_visibility_refused(
                "repository count reads require database-visible row-policy predicates",
            ));
        }
        let query = self.query;
        query
            .count_with_visibility_in_transaction(
                self.hook_ctx,
                visibility.predicate_expression().as_ref(),
            )
            .await
    }

    /// Whether [`Self::count`] is above zero; it has the same access checks and refusals.
    pub async fn exists(self) -> crate::Result<bool> {
        Ok(self.count().await? > 0)
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
/// The write being shaped, as seen by a [`WriteInputTransform`](super::WriteInputTransform).
///
/// It carries the entity name, the [`WriteOrigin`], the GraphQL request when the write came
/// from one, and the database or transaction the write runs on.
pub struct WriteInputContext<'ctx, 'tx, B: WriteBackend = DefaultWriteBackend> {
    graphql_ctx: Option<&'ctx async_graphql::Context<'ctx>>,
    entity_name: &'static str,
    origin: WriteOrigin,
    database: Option<&'ctx crate::db::Database<B>>,
    mutation_ctx: Option<&'ctx mut MutationContext<'tx, B>>,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
/// A read issued from a [`WriteInputContext`] while shaping a write input.
///
/// Unlike [`MutationQuery`], a `WriteQuery` does **not** apply entity, row or field
/// policies to what it reads, and without [`Self::limit`] it reads every matching row. It is
/// meant for trusted input-shaping code: never return its rows to a client without
/// applying the caller's read policies. Outside a transaction it also runs without a
/// database authorization context.
pub struct WriteQuery<'ctx, 'write, 'tx, T, B: WriteBackend = DefaultWriteBackend>
where
    T: DatabaseEntity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    write_ctx: &'ctx mut WriteInputContext<'write, 'tx, B>,
    query: EntityQuery<T, B>,
    limit: Option<i64>,
    offset: i64,
    max_limit: Option<i64>,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl<'ctx, 'write, B> WriteInputContext<'ctx, 'write, B>
where
    B: WriteBackend,
{
    /// A write-input context for a generated GraphQL mutation, run on `db` with the request
    /// `ctx`. Its [`origin`](Self::origin) is [`WriteOrigin::GraphqlMutation`].
    pub fn graphql(
        db: &'ctx crate::db::Database<B>,
        ctx: &'ctx async_graphql::Context<'ctx>,
        entity_name: &'static str,
    ) -> Self {
        Self {
            graphql_ctx: Some(ctx),
            entity_name,
            origin: WriteOrigin::GraphqlMutation,
            database: Some(db),
            mutation_ctx: None,
        }
    }

    /// A write-input context for a Rust repository write on `db`, with no GraphQL request.
    /// Its [`origin`](Self::origin) is [`WriteOrigin::Repository`].
    pub fn repository(db: &'ctx crate::db::Database<B>, entity_name: &'static str) -> Self {
        Self {
            graphql_ctx: None,
            entity_name,
            origin: WriteOrigin::Repository,
            database: Some(db),
            mutation_ctx: None,
        }
    }

    /// A write-input context for a write made on an existing transaction `hook_ctx`, with no
    /// GraphQL request. Its origin is [`WriteOrigin::InternalMutationHook`] when a mutation hook is
    /// running on that transaction and [`WriteOrigin::Repository`] otherwise.
    pub fn internal(
        entity_name: &'static str,
        hook_ctx: &'ctx mut MutationContext<'write, B>,
    ) -> Self {
        Self {
            graphql_ctx: None,
            entity_name,
            origin: if hook_ctx
                .hook_depth
                .load(std::sync::atomic::Ordering::Relaxed)
                > 0
            {
                WriteOrigin::InternalMutationHook
            } else {
                WriteOrigin::Repository
            },
            database: None,
            mutation_ctx: Some(hook_ctx),
        }
    }

    /// Construct a GraphQL-origin write-input context on an already pinned
    /// mutation transaction.
    #[doc(hidden)]
    pub fn graphql_in_transaction(
        ctx: &'ctx async_graphql::Context<'ctx>,
        entity_name: &'static str,
        hook_ctx: &'ctx mut MutationContext<'write, B>,
    ) -> Self {
        Self {
            graphql_ctx: Some(ctx),
            entity_name,
            origin: WriteOrigin::GraphqlMutation,
            database: None,
            mutation_ctx: Some(hook_ctx),
        }
    }

    /// Construct a repository-origin write-input context on an already pinned
    /// mutation transaction.
    #[doc(hidden)]
    pub fn repository_in_transaction(
        entity_name: &'static str,
        hook_ctx: &'ctx mut MutationContext<'write, B>,
    ) -> Self {
        Self {
            graphql_ctx: None,
            entity_name,
            origin: WriteOrigin::Repository,
            database: None,
            mutation_ctx: Some(hook_ctx),
        }
    }

    /// The GraphQL request that triggered the write, or `None` for a repository or hook write.
    pub fn graphql_ctx(&self) -> Option<&async_graphql::Context<'ctx>> {
        self.graphql_ctx
    }

    /// The Rust entity type name being written.
    pub fn entity_name(&self) -> &'static str {
        self.entity_name
    }

    /// Where the write came from.
    pub fn origin(&self) -> WriteOrigin {
        self.origin
    }

    /// Access the database for this write. A read snapshot refuses access.
    pub fn database(&self) -> crate::Result<&crate::db::Database<B>> {
        if let Some(db) = self.database {
            Ok(db)
        } else {
            self.mutation_ctx
                .as_deref()
                .expect("write input context missing database and mutation context")
                .database()
        }
    }

    /// Clone the value of type `T` that the host attached to the GraphQL request.
    ///
    /// `None` when there is no GraphQL request or no such value. This reads host-supplied
    /// request data and does not authenticate; use [`auth_subject`](Self::auth_subject).
    pub fn actor<T>(&self) -> Option<T>
    where
        T: Clone + Send + Sync + 'static,
    {
        self.graphql_ctx
            .and_then(|ctx| ctx.data_opt::<T>())
            .cloned()
    }

    /// The typed transient input of the mutation being shaped; see
    /// [`MutationContext::transient_input`]. `None` outside a transaction.
    pub fn transient_input<T>(&self) -> Option<&T>
    where
        T: Send + Sync + 'static,
    {
        self.mutation_ctx.as_deref()?.transient_input::<T>()
    }

    /// The authenticated subject id of the GraphQL request.
    ///
    /// # Errors
    ///
    /// Fails when the write has no GraphQL request, or with the public `UNAUTHENTICATED` error
    /// when the request holds no typed `AuthSubject`.
    pub fn auth_user(&self) -> async_graphql::Result<String> {
        self.graphql_ctx
            .ok_or_else(|| async_graphql::Error::new("missing GraphQL context for auth user"))?
            .auth_user_id()
    }

    /// The authenticated [`AuthSubject`] of the GraphQL request.
    ///
    /// # Errors
    ///
    /// Fails when the write has no GraphQL request, or with the public `UNAUTHENTICATED` error
    /// when the request holds no typed `AuthSubject`.
    pub fn auth_subject(&self) -> async_graphql::Result<AuthSubject> {
        self.graphql_ctx
            .ok_or_else(|| async_graphql::Error::new("missing GraphQL context for auth subject"))?
            .auth_subject()
    }

    /// Start a [`WriteQuery`] on this write's database or transaction. It is not
    /// policy-filtered.
    pub fn query<'a, T>(&'a mut self) -> WriteQuery<'a, 'ctx, 'write, T, B>
    where
        T: DatabaseEntity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    {
        WriteQuery {
            write_ctx: self,
            query: EntityQuery::new(),
            limit: None,
            offset: 0,
            max_limit: None,
        }
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl<'ctx, 'write, 'tx, T, B> WriteQuery<'ctx, 'write, 'tx, T, B>
where
    B: WriteBackend,
    T: DatabaseEntity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    /// Add a filter. Repeated calls narrow the result.
    pub fn filter<F>(mut self, filter: F) -> Self
    where
        F: DatabaseFilter,
    {
        self.query = self.query.filter(&filter);
        self
    }

    /// Append one ordering term. Terms apply in call order, the first being the primary key.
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
        fields: impl IntoIterator<Item = (K, super::super::OrderDirection)>,
    ) -> Self
    where
        K: super::super::DatabaseOrderField,
    {
        for (field, direction) in fields {
            self = self.order_by(field.order(direction));
        }
        self
    }

    /// Append the entity's declared default sort as an ordering term.
    pub fn default_order(mut self) -> Self {
        self.query = self.query.default_order();
        self
    }

    /// Read at most `limit` rows, exactly. A limit above the database's
    /// maximum page limit fails with `PAGE_LIMIT_EXCEEDED` instead of being
    /// reduced; see [`PaginationConfig::checked_explicit_limit`](super::super::query::PaginationConfig::checked_explicit_limit).
    /// Without a limit the read is unbounded.
    pub fn limit(mut self, limit: i64) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Override the database's maximum page limit for this read only.
    ///
    /// Trusted internal reads that carry their own bound use this instead of
    /// raising the maximum for every caller of the database. The read stays
    /// bounded: a [`Self::limit`] above `maximum` still fails with
    /// `PAGE_LIMIT_EXCEEDED`, and an unlimited `fetch_all` fails closed when
    /// more than `maximum` rows match. Never pass a value a client chose
    /// without validating it first. A negative `maximum` is treated as `0`.
    pub fn with_max_limit(mut self, maximum: i64) -> Self {
        self.max_limit = Some(maximum.max(0));
        self
    }

    /// Skip `offset` matching rows. A negative offset is treated as `0`.
    pub fn offset(mut self, offset: i64) -> Self {
        self.offset = offset.max(0);
        self
    }

    /// Apply `page.limit` with [`Self::limit`] and `page.offset` with
    /// [`Self::offset`]. The page limit is not clamped.
    pub fn paginate(mut self, page: super::super::query::PageInput) -> Self {
        self.offset = page.offset();
        if let Some(limit) = page.limit {
            self.limit = Some(limit);
        }
        self
    }

    fn bounded_query(&self, cap: Option<i64>) -> crate::Result<EntityQuery<T, B>> {
        let limit = match self.limit {
            Some(limit) => Some(
                self.write_ctx
                    .database()?
                    .pagination_config()
                    .with_read_maximum(self.max_limit)
                    .checked_explicit_limit(limit)
                    .map_err(crate::graphql::errors::sqlx_error_from_public)?,
            ),
            None => None,
        };
        let limit = match (limit, cap) {
            (Some(limit), Some(cap)) => Some(limit.min(cap)),
            (limit, cap) => limit.or(cap),
        };
        // The limit is checked above, so both read paths apply it exactly.
        Ok(self
            .query
            .clone()
            .paginate(&super::super::query::PageInput {
                limit,
                offset: Some(self.offset),
            }))
    }

    /// Fetch every matching row, or the explicit [`Self::limit`] and [`Self::offset`] page.
    ///
    /// Without a limit the read is unbounded. No read policy is applied.
    ///
    /// # Errors
    ///
    /// Fails with `PAGE_LIMIT_EXCEEDED` for an explicit limit above the maximum page limit and
    /// when the write context refuses its database handle, as a read snapshot does.
    pub async fn fetch_all(self) -> crate::Result<Vec<T>> {
        let query = self.bounded_query(None)?;
        if let Some(hook_ctx) = self.write_ctx.mutation_ctx.as_deref_mut() {
            query.fetch_all_in_transaction(hook_ctx).await
        } else {
            query
                .fetch_all_with_auth_and_pagination(
                    self.write_ctx.database()?,
                    None,
                    super::super::query::PaginationConfig::unbounded(),
                )
                .await
        }
    }

    /// Fetch the first matching row, applying the same ordering and offset as [`Self::fetch_all`].
    /// No read policy is applied.
    pub async fn fetch_one(self) -> crate::Result<Option<T>> {
        let query = self.bounded_query(Some(1))?;
        if let Some(hook_ctx) = self.write_ctx.mutation_ctx.as_deref_mut() {
            query.fetch_one_in_transaction(hook_ctx).await
        } else {
            Ok(query
                .fetch_all_with_auth_and_pagination(
                    self.write_ctx.database()?,
                    None,
                    super::super::query::PaginationConfig::unbounded(),
                )
                .await?
                .into_iter()
                .next())
        }
    }

    /// Count the matching rows. No read policy is applied.
    pub async fn count(self) -> crate::Result<i64> {
        let query = self.query;
        if let Some(hook_ctx) = self.write_ctx.mutation_ctx.as_deref_mut() {
            query.count_in_transaction(hook_ctx).await
        } else {
            query.count(self.write_ctx.database()?).await
        }
    }

    /// Whether [`Self::count`] is above zero.
    pub async fn exists(self) -> crate::Result<bool> {
        Ok(self.count().await? > 0)
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
fn sql_value_is_null(value: &SqlValue) -> bool {
    match value {
        SqlValue::StringNull
        | SqlValue::BytesNull
        | SqlValue::JsonNull
        | SqlValue::UuidNull
        | SqlValue::IntNull
        | SqlValue::FloatNull
        | SqlValue::DecimalNull(_)
        | SqlValue::BoolNull
        | SqlValue::Null => true,
        #[cfg(feature = "time")]
        SqlValue::OffsetDateTimeNull => true,
        SqlValue::MssqlTyped(typed) => sql_value_is_null(typed.value()),
        SqlValue::String(_)
        | SqlValue::PgKeysetString(_)
        | SqlValue::Temporal(_)
        | SqlValue::Bytes(_)
        | SqlValue::Json(_)
        | SqlValue::Uuid(_)
        | SqlValue::Int(_)
        | SqlValue::Float(_)
        | SqlValue::Decimal(_)
        | SqlValue::Bool(_) => false,
    }
}
