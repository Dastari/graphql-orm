use super::super::core::{DbAuthContext, EntityMetadata};
use super::super::{DefaultBackend, OrmBackend};
use super::entity_query::EntityQuery;
use super::pagination::{
    PageInput, PaginationConfig, RepositoryBound, RowCheckMode, VisibleRowScan,
    repository_read_plan, slice_matching_candidates,
};
use super::traits::{
    DatabaseFilter, DatabaseOrderBy, DatabaseOrderField, Entity, FromSqlRow, OrderDirection,
};
use std::any::Any;
use std::marker::PhantomData;

/// Backend-neutral, policy-aware query builder for macro-generated repository entities.
///
/// Unlike the legacy pool-bound compatibility builders, this type is bound to a
/// [`Database`](crate::db::Database), applies configured entity and row policy
/// decisions on the repository surface, and bounds every read by the
/// database's maximum page limit before executing SQL.
///
/// The bound never truncates silently: an explicit [`Self::limit`] above the
/// maximum, or an unlimited [`Self::fetch_all`] that matches more rows than the
/// maximum, fails with `PAGE_LIMIT_EXCEEDED`.
///
/// When the row policy decides rows in Rust (a row policy is installed and its
/// Repository-surface decision is `CallbackOnly` or `Prefilter`; a `Complete`
/// predicate is added to the SQL and keeps one query),
/// [`Self::limit`] and [`Self::offset`] count visible rows: the read scans
/// candidate batches in order until the page is complete, reading at most
/// [`PaginationConfig::max_scanned_rows`] candidates, and fails with
/// `PAGE_LIMIT_EXCEEDED` rather than return a short page.
pub struct RepositoryQuery<'a, T, F, O, B: OrmBackend = DefaultBackend> {
    db: &'a crate::db::Database<B>,
    auth: Option<DbAuthContext>,
    query: EntityQuery<T, B>,
    limit: Option<i64>,
    offset: i64,
    max_limit: Option<i64>,
    max_scanned_rows: Option<i64>,
    _inputs: PhantomData<(F, O)>,
}

/// Which repository read is being served.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RepositoryRead {
    All,
    First,
    OptionalOne,
}

impl<'a, T, F, O, B> RepositoryQuery<'a, T, F, O, B>
where
    B: OrmBackend,
    T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    F: DatabaseFilter + Clone + Send + Sync + 'static,
    O: DatabaseOrderBy,
{
    /// Create a bounded repository query associated with `db`.
    pub fn new(db: &'a crate::db::Database<B>) -> Self {
        Self {
            db,
            auth: None,
            query: EntityQuery::new(),
            limit: None,
            offset: 0,
            max_limit: None,
            max_scanned_rows: None,
            _inputs: PhantomData,
        }
    }

    /// Apply backend-neutral transaction-style database authorization to this read.
    pub fn with_auth(mut self, auth: Option<&DbAuthContext>) -> Self {
        self.auth = auth.cloned();
        self
    }

    /// Bind the server-supplied [`PolicyClock`](super::super::PolicyClock) for
    /// derived scalar predicates, ordering, and row-policy evaluation on this
    /// repository read.
    pub fn with_policy_clock(mut self, clock: super::super::PolicyClock) -> Self {
        self.query = self.query.with_policy_clock(clock);
        self
    }

    /// Apply one generated typed filter.
    pub fn filter(mut self, filter: F) -> Self {
        self.query = self.query.filter_with_entity_matching(&filter);
        self
    }

    /// Add one generated deterministic ordering input.
    ///
    /// Calls compose in call order: the first call is the primary sort key.
    /// One input value with several fields set sorts in the entity's field
    /// **declaration** order, not in the order the fields are written, because
    /// a struct literal carries no field order. Use one call per field, or
    /// [`Self::order_by_fields`], when precedence matters.
    pub fn order_by(mut self, order: O) -> Self {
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
        K: DatabaseOrderField<OrderBy = O>,
    {
        for (field, direction) in fields {
            self = self.order_by(field.order(direction));
        }
        self
    }

    /// Apply the entity's declared default ordering.
    pub fn default_order(mut self) -> Self {
        self.query = self.query.default_order();
        self
    }

    /// Read at most `limit` rows.
    ///
    /// The limit is exact: it is never reduced to the database's maximum page
    /// limit, so a `limit(bound + 1)` overflow check sees the extra row. A
    /// limit above [`PaginationConfig::max_limit`] makes the fetch fail with
    /// `PAGE_LIMIT_EXCEEDED`, and a negative limit with `INVALID_INPUT`; see
    /// [`PaginationConfig::checked_explicit_limit`].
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
    /// [`PaginationConfig::max_scanned_rows`].
    ///
    /// It applies only when the row policy decides rows in Rust. A negative
    /// `budget` is treated as `0`.
    pub fn with_max_scanned_rows(mut self, budget: i64) -> Self {
        self.max_scanned_rows = Some(budget.max(0));
        self
    }

    /// Skip `offset` matching rows. A negative offset is treated as `0`.
    ///
    /// When the row policy decides rows in Rust, the skipped rows are visible
    /// rows.
    pub fn offset(mut self, offset: i64) -> Self {
        self.offset = offset.max(0);
        self
    }

    async fn authorize(self) -> crate::Result<(Self, &'static EntityMetadata)> {
        let metadata = T::metadata();
        self.db
            .ensure_entity_access(
                None,
                metadata.entity_name,
                metadata.read_policy,
                super::super::core::EntityAccessKind::Read,
                super::super::core::EntityAccessSurface::Repository,
            )
            .await
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
        Ok((self, metadata))
    }

    fn row_policy_authority(&self) -> crate::graphql::auth::PolicyAuthority<'_> {
        match self.query.policy_clock {
            Some(clock) => self.db.policy_authority().with_policy_clock(clock),
            None => self.db.policy_authority(),
        }
    }

    async fn row_is_readable(&self, metadata: &EntityMetadata, row: &T) -> crate::Result<bool> {
        let authority = self.row_policy_authority();
        let call = self.db.can_read_row_as(
            authority,
            None,
            metadata.entity_name,
            metadata.read_policy,
            super::super::core::EntityAccessSurface::Repository,
            row as &(dyn Any + Send + Sync),
        );
        match authority.policy_clock() {
            Some(clock) => super::super::with_scoped_policy_clock(clock, call).await,
            None => call.await,
        }
        .map_err(crate::graphql::errors::sqlx_error_from_graphql)
    }

    async fn ensure_fields_readable(
        &self,
        metadata: &EntityMetadata,
        row: &T,
    ) -> crate::Result<()> {
        for field in T::repository_field_policies() {
            self.db
                .ensure_repository_readable_field(
                    None,
                    metadata.entity_name,
                    field.api_name,
                    field.read_policy,
                    Some(row as &(dyn Any + Send + Sync)),
                )
                .await
                .map_err(crate::graphql::errors::sqlx_error_from_public)?;
        }
        Ok(())
    }

    /// Read one SQL window and keep its readable rows. Also reports whether
    /// the row check refused any row of the window, and how many rows the
    /// window read.
    async fn fetch_window(
        &self,
        metadata: &EntityMetadata,
        bound: RepositoryBound,
        offset: i64,
    ) -> crate::Result<(Vec<T>, bool, usize)> {
        // The bound is resolved by the caller, so the SQL read applies it exactly.
        let (rows, read) = if self.query.requires_in_memory_filtering() {
            // As on the plain path, every candidate is read and the residual
            // in-memory predicates filter them before the page is sliced; the
            // candidate count is kept for a later rescan's budget.
            let candidates = self
                .query
                .fetch_candidates_with_auth(self.db, self.auth.as_ref(), 0, None)
                .await?;
            let read = candidates.len();
            (
                slice_matching_candidates(candidates, bound.sql_limit(), offset),
                read,
            )
        } else {
            let rows = self
                .query
                .clone()
                .paginate(&PageInput {
                    limit: bound.sql_limit(),
                    offset: Some(offset),
                })
                .fetch_all_with_auth_and_pagination(
                    self.db,
                    self.auth.as_ref(),
                    PaginationConfig::unbounded(),
                )
                .await?;
            let read = rows.len();
            (rows, read)
        };
        bound.check_overflow(rows.len())?;
        let mut visible = Vec::with_capacity(rows.len());
        let mut refused = false;
        for row in rows {
            if self.row_is_readable(metadata, &row).await? {
                self.ensure_fields_readable(metadata, &row).await?;
                visible.push(row);
            } else {
                refused = true;
            }
        }
        Ok((visible, refused, read))
    }

    async fn fetch_visible(self, read: RepositoryRead) -> crate::Result<Vec<T>> {
        let (mut this, metadata) = self.authorize().await?;
        if this.query.has_clock_conflict() {
            return Err(super::super::policy_clock::conflicting_policy_clock_sqlx_error());
        }
        // Resolve the read decision once. Its predicate narrows the base query,
        // so the initial SQL window and the scan both carry it.
        let mut view = super::super::core::PolicyView::of(this.db);
        if let Some(clock) = this.query.policy_clock {
            view.authority = view.authority.with_policy_clock(clock);
        }
        let plan_call = repository_read_plan::<T, B>(view, Some(&mut this.query));
        let mode = match view.authority.policy_clock() {
            Some(clock) => super::super::with_scoped_policy_clock(clock, plan_call).await?,
            None => plan_call.await?,
        };
        let config = this
            .db
            .pagination_config()
            .with_read_maximum(this.max_limit)
            .with_read_scan_budget(this.max_scanned_rows);
        let bound = match read {
            RepositoryRead::All => config.repository_bound(this.limit)?,
            RepositoryRead::First => config.repository_scan_bound(this.limit)?,
            // Cardinality checks always use one bounded look-ahead row. This
            // must not be clamped to a configured maximum of one, or a second
            // matching row could be mistaken for a unique result.
            RepositoryRead::OptionalOne => RepositoryBound::Exact(2),
        };
        // How many visible rows a bounded read returns.
        let take = match (read, bound) {
            (RepositoryRead::First, RepositoryBound::Exact(limit)) => Some(limit.min(1)),
            (_, RepositoryBound::Exact(limit)) => Some(limit),
            _ => None,
        };
        // An empty page needs no read. Authorization, the read decision and
        // the limit are already checked, so a refused read is still refused.
        if take == Some(0) {
            return Ok(Vec::new());
        }
        // Without a residual check, the read is one window, as it always was.
        // The scan budget applies only once a scan is needed.
        let mut budget = config.max_scanned_rows;
        if mode != RowCheckMode::Residual {
            let (rows, refused, read) = this.fetch_window(metadata, bound, this.offset).await?;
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
        let overflow = match (take, bound) {
            (None, RepositoryBound::FailClosed(maximum)) => Some(maximum),
            _ => None,
        };
        let mut scan =
            VisibleRowScan::new(this.offset, take, budget).with_overflow_after_skip(overflow);
        let mut visible = Vec::new();
        while let Some(batch) = scan.next_batch()? {
            let rows = this
                .query
                .fetch_candidates_with_auth(
                    this.db,
                    this.auth.as_ref(),
                    batch.offset,
                    Some(batch.fetch),
                )
                .await?;
            let fetched = rows.len();
            let mut examined = 0;
            for (row, matches) in rows.into_iter().take(batch.examine) {
                if !scan.wants_more() {
                    break;
                }
                examined += 1;
                scan.count_candidate(matches)?;
                let readable = matches && this.row_is_readable(metadata, &row).await?;
                if scan.record(readable) {
                    this.ensure_fields_readable(metadata, &row).await?;
                    visible.push(row);
                }
            }
            scan.finish_batch(batch, fetched, examined);
        }
        Ok(visible)
    }

    /// Fetch every visible matching row, never a silently truncated subset.
    ///
    /// With [`Self::limit`], at most that many rows are returned. Without one,
    /// at most [`PaginationConfig::max_limit`] rows are read, and the fetch
    /// fails with `PAGE_LIMIT_EXCEEDED` when more rows match; page explicitly
    /// with [`Self::limit`] and [`Self::offset`] to read a larger set. The
    /// configured `default_limit` does not apply to repository reads.
    ///
    /// When the row policy decides rows in Rust, the limit and offset count
    /// visible rows and the read may take more candidate rows than it
    /// returns, up to [`PaginationConfig::max_scanned_rows`] for the whole
    /// scan, with or without a limit; it fails with `PAGE_LIMIT_EXCEEDED`
    /// when that budget runs out before the read is complete.
    ///
    /// The overflow check counts matching rows before row policy is applied,
    /// so it fails safe: a caller can be refused because of rows it cannot
    /// see. The error does not say how many rows matched. With an offset and a
    /// row policy that decides rows in Rust, the count starts after the
    /// skipped visible rows, and the scan budget applies as well; whichever
    /// bound is reached first refuses the read.
    ///
    /// # Errors
    ///
    /// Returns `PAGE_LIMIT_EXCEEDED` as described above, `INVALID_INPUT` for a
    /// negative limit, or a safe authorization, query-rendering, backend, or
    /// row-decoding error. Declared policies without the required provider
    /// fail closed.
    pub async fn fetch_all(self) -> crate::Result<Vec<T>> {
        self.fetch_visible(RepositoryRead::All).await
    }

    /// Fetch the first visible row.
    ///
    /// Reads at most [`Self::limit`] rows, or [`PaginationConfig::max_limit`]
    /// rows without one, and returns the first that passes row policy. More
    /// matching rows are not an error. When the row policy decides rows in
    /// Rust, it returns the first visible row after the [`Self::offset`]
    /// visible rows, scanning within [`PaginationConfig::max_scanned_rows`].
    ///
    /// # Errors
    ///
    /// Returns the same safe errors as [`Self::fetch_all`], except that an
    /// omitted limit fails with `PAGE_LIMIT_EXCEEDED` only when the row scan
    /// budget runs out first.
    pub async fn fetch_first(self) -> crate::Result<Option<T>> {
        Ok(self
            .fetch_visible(RepositoryRead::First)
            .await?
            .into_iter()
            .next())
    }

    /// Fetch zero or one visible row, failing closed if more than one row is visible.
    ///
    /// # Errors
    ///
    /// Returns a cardinality error for multiple visible rows, or the same safe
    /// errors as [`Self::fetch_all`].
    pub async fn fetch_optional_one(self) -> crate::Result<Option<T>> {
        let rows = self.fetch_visible(RepositoryRead::OptionalOne).await?;
        if rows.len() > 1 {
            return Err(sqlx::Error::Protocol(
                "repository optional-one query matched more than one row".to_string(),
            ));
        }
        Ok(rows.into_iter().next())
    }
}
