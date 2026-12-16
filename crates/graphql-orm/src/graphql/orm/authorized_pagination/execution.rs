use super::super::*;
use super::keyset::{
    AuthorizedKeysetEntity, bind_keyset_fingerprint_with_clock, runtime_keyset_order,
};
use super::scan_cursor::{
    AuthorizedClockPage, AuthorizedScanInput, AuthorizedScanPage, ScanCursors, ScanPageInfo,
    ScanStatus, scan_caller_binding,
};
use super::visibility::{ReadVisibility, keyset_read_visibility_refusal};
use super::{input_error, invalid, query_error};
use crate::db::Database;
use crate::graphql::errors::OrmPublicError;
use crate::graphql::pagination::*;

impl<T, B> EntityQuery<T, B>
where
    B: OrmBackend,
    T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    /// AND an already resolved policy with caller filters. Does not enforce
    /// entity/operation access or execute residual callbacks by itself.
    pub fn with_read_visibility(
        mut self,
        visibility: &ReadVisibility,
    ) -> async_graphql::Result<Self> {
        visibility.validate::<T, B>()?;
        if let ReadVisibility::Complete(p) | ReadVisibility::Prefilter(p) = visibility {
            // The policy keeps its own bind values, apart from the caller's
            // clauses and values. A statement composes them when it is
            // rendered, after validating the caller's on their own.
            self.attach_policy(p.root_expression());
        }
        Ok(self)
    }

    fn access_surface(ctx: Option<&async_graphql::Context<'_>>) -> EntityAccessSurface {
        if ctx.is_some() {
            EntityAccessSurface::GraphqlQuery
        } else {
            EntityAccessSurface::Repository
        }
    }

    async fn authorize_entity_access(
        db: &Database<B>,
        ctx: Option<&async_graphql::Context<'_>>,
    ) -> async_graphql::Result<EntityAccessSurface> {
        let surface = Self::access_surface(ctx);
        db.ensure_entity_access(
            ctx,
            T::entity_name(),
            T::metadata().read_policy,
            EntityAccessKind::Read,
            surface,
        )
        .await
        .map_err(crate::graphql::errors::graphql_error_from_callback)?;
        Ok(surface)
    }

    async fn resolve_read_visibility(
        db: &Database<B>,
        authority: crate::graphql::auth::PolicyAuthority<'_>,
        ctx: Option<&async_graphql::Context<'_>>,
        surface: EntityAccessSurface,
    ) -> async_graphql::Result<ReadVisibility> {
        let call = db.read_visibility_as::<T>(authority, ctx, surface);
        match authority.policy_clock() {
            Some(clock) => super::super::with_scoped_policy_clock(clock, call).await,
            None => call.await,
        }
        .map_err(crate::graphql::errors::graphql_error_from_callback)
    }

    async fn authorize_page_fields(
        db: &Database<B>,
        ctx: Option<&async_graphql::Context<'_>>,
        rows: &[T],
    ) -> async_graphql::Result<()> {
        // GraphQL field resolvers retain their existing selection-aware checks.
        if ctx.is_none() {
            for row in rows {
                for field in T::repository_field_policies() {
                    db.ensure_repository_readable_field(
                        None,
                        T::entity_name(),
                        field.api_name,
                        field.read_policy,
                        Some(row),
                    )
                    .await
                    .map_err(|e| e.into_graphql_error())?;
                }
            }
        }
        Ok(())
    }
}

impl<T, B> EntityQuery<T, B>
where
    B: OrmBackend,
    T: AuthorizedKeysetEntity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    async fn authorize_keyset_order_fields(
        db: &Database<B>,
        ctx: Option<&async_graphql::Context<'_>>,
        order: &[KeysetOrderColumn],
        runtime: bool,
        row: Option<&T>,
    ) -> async_graphql::Result<()> {
        if row.is_none() {
            B::validate_keyset_order(db.pool(), order)
                .map_err(OrmPublicError::into_graphql_error)?;
        }
        for part in order {
            let (api_name, policy, graphql_readable) = if runtime {
                let field = T::KEYSET_FIELDS
                    .iter()
                    .find(|field| field.column == part.column)
                    .ok_or_else(invalid)?;
                (field.api_name, field.read_policy, true)
            } else {
                let field = T::KEYSET_CURSOR_FIELDS
                    .iter()
                    .find(|field| field.column == part.column)
                    .ok_or_else(invalid)?;
                (field.api_name, field.read_policy, field.graphql_readable)
            };
            let record = row.map(|row| row as &(dyn std::any::Any + Send + Sync));
            if let Some(ctx) = ctx {
                if !graphql_readable {
                    return Err(OrmPublicError::forbidden().into_graphql_error());
                }
                db.ensure_readable_field(ctx, T::entity_name(), api_name, policy, record)
                    .await
                    .map_err(crate::graphql::errors::graphql_error_from_callback)?;
            } else {
                db.ensure_repository_readable_field(
                    None,
                    T::entity_name(),
                    api_name,
                    policy,
                    record,
                )
                .await
                .map_err(|error| error.into_graphql_error())?;
            }
            for source_api_name in T::keyset_column_source_fields(part.column) {
                let source = T::repository_field_policies()
                    .iter()
                    .find(|field| field.api_name == *source_api_name)
                    .ok_or_else(invalid)?;
                if let Some(ctx) = ctx {
                    db.ensure_readable_field(
                        ctx,
                        T::entity_name(),
                        source.api_name,
                        source.read_policy,
                        record,
                    )
                    .await
                    .map_err(crate::graphql::errors::graphql_error_from_callback)?;
                } else {
                    db.ensure_repository_readable_field(
                        None,
                        T::entity_name(),
                        source.api_name,
                        source.read_policy,
                        record,
                    )
                    .await
                    .map_err(|error| error.into_graphql_error())?;
                }
            }
        }
        Ok(())
    }

    fn resolve_keyset_terms(
        order: &[KeysetOrderColumn],
        clock: Option<PolicyClock>,
    ) -> async_graphql::Result<Vec<super::super::query::ResolvedKeysetTerm>> {
        order
            .iter()
            .map(|part| {
                super::super::query::ResolvedKeysetTerm::resolve::<T>(B::DIALECT, *part, clock)
            })
            .collect()
    }

    /// Look up what the bound of `values` needs to know about the live columns: see
    /// [`super::super::query::MssqlCursorText`].
    async fn prepare_keyset_bound(
        db: &Database<B>,
        auth: Option<&DbAuthContext>,
        terms: &mut [super::super::query::ResolvedKeysetTerm],
        values: &[KeysetValue],
    ) -> async_graphql::Result<()> {
        if let Some((sql, binds, wanted)) =
            super::super::query::mssql_collation_lookup::<T>(terms, values)
        {
            let rows = B::fetch_rows_with_auth(db.pool(), &sql, &binds, auth)
                .await
                .map_err(query_error)?;
            db.observe_read(&sql, rows.len());
            super::super::query::apply_mssql_collations::<B>(terms, &wanted, &rows)
                .map_err(query_error)?;
        }
        Ok(())
    }

    fn keyset_sorts(
        terms: &[super::super::query::ResolvedKeysetTerm],
        backward: bool,
    ) -> impl Iterator<Item = SortExpression> {
        terms.iter().map(move |term| {
            if backward {
                term.reversed().to_sort_expression()
            } else {
                term.to_sort_expression()
            }
        })
    }

    fn apply_keyset_order_terms(
        query: &mut Self,
        terms: &[super::super::query::ResolvedKeysetTerm],
        backward: bool,
    ) {
        query.order_clauses.clear();
        query.order_values.clear();
        for sort in Self::keyset_sorts(terms, backward) {
            query.order_clauses.push(sort.clause);
            query.order_values.push(sort.values);
        }
    }

    fn keyset_bound(
        mut self,
        order: &[KeysetOrderColumn],
        terms: &[super::super::query::ResolvedKeysetTerm],
        values: &[KeysetValue],
        before: bool,
        inclusive: bool,
    ) -> async_graphql::Result<Self> {
        let cursor = super::super::query::bind_entity_keyset_cursor::<T, B>(order, values)
            .map_err(|e| e.into_graphql_error())?;
        let (clause, binds) = super::super::query::render_keyset_bound_terms(
            B::DIALECT,
            terms,
            &cursor,
            self.values.len() + 1,
            before,
            inclusive,
        )
        .map_err(|e| e.into_graphql_error())?;
        self = self.where_values(&clause, binds);
        Ok(self)
    }

    /// The rows that a bounded read running to the end of the order passed over:
    /// their first order column is declared `NOT NULL` and holds `NULL`. `None`
    /// where the cursor bound itself reaches them.
    ///
    /// `self` carries the same visibility and caller filter as the read, without
    /// its cursor bound, so a row outside them is never found.
    fn unreached_nulls(
        &self,
        terms: &[super::super::query::ResolvedKeysetTerm],
        before: bool,
    ) -> Option<Self> {
        super::super::query::unreached_null_predicate(B::DIALECT, terms, before)
            .map(|predicate| self.clone().where_values(&predicate, Vec::new()))
    }

    /// Fail when a bounded read ended without a row it should have reached.
    async fn refuse_unreached_null(
        &self,
        db: &Database<B>,
        auth: Option<&DbAuthContext>,
        terms: &[super::super::query::ResolvedKeysetTerm],
        before: bool,
    ) -> async_graphql::Result<()> {
        if let Some(unreached) = self.unreached_nulls(terms, before)
            // There is normally no such row, so no order leads to one: it could only
            // make the planner walk the order's index.
            && unreached
                .exists_with_auth(db, auth, Vec::new())
                .await
                .map_err(query_error)?
        {
            return Err(query_error(super::super::query::null_in_not_null_column()));
        }
        Ok(())
    }

    /// [`Self::refuse_unreached_null`] for a scan, which steps over rows a row
    /// callback hides: such a row does not fail it either, when it decodes.
    async fn refuse_unreached_null_in_scan(
        &self,
        db: &Database<B>,
        authority: crate::graphql::auth::PolicyAuthority<'_>,
        ctx: Option<&async_graphql::Context<'_>>,
        auth: Option<&DbAuthContext>,
        visibility: &ReadVisibility,
        terms: &[super::super::query::ResolvedKeysetTerm],
    ) -> async_graphql::Result<()> {
        const CANDIDATES: usize = 100;
        if !visibility.requires_residual_checks() {
            return self.refuse_unreached_null(db, auth, terms, false).await;
        }
        // The callback judges decoded rows. Where the backend's decoder rejects the
        // `NULL`, this read fails with its error.
        let rows = match self.unreached_nulls(terms, false) {
            Some(unreached) => unreached.bounded_rows(db, auth, CANDIDATES as i64).await?,
            None => Vec::new(),
        };
        // More candidates than this stay unjudged, so the scan is not complete.
        let mut unreached = rows.len() == CANDIDATES;
        for row in &rows {
            unreached |= Self::can_read_candidate(db, authority, ctx, row).await?;
        }
        if unreached {
            Err(query_error(super::super::query::null_in_not_null_column()))
        } else {
            Ok(())
        }
    }

    async fn can_read_candidate(
        db: &Database<B>,
        authority: crate::graphql::auth::PolicyAuthority<'_>,
        ctx: Option<&async_graphql::Context<'_>>,
        row: &T,
    ) -> async_graphql::Result<bool> {
        let surface = Self::access_surface(ctx);
        let call = db.can_read_row_as(
            authority,
            ctx,
            T::entity_name(),
            T::metadata().read_policy,
            surface,
            row,
        );
        match authority.policy_clock() {
            Some(clock) => super::super::with_scoped_policy_clock(clock, call).await,
            None => call.await,
        }
        .map_err(crate::graphql::errors::graphql_error_from_callback)
    }

    async fn bounded_rows(
        &self,
        db: &Database<B>,
        auth: Option<&DbAuthContext>,
        limit: i64,
    ) -> async_graphql::Result<Vec<T>> {
        self.clone()
            .paginate(&PageInput {
                limit: Some(limit),
                offset: Some(0),
            })
            .fetch_all_with_auth_and_pagination(db, auth, PaginationConfig::unbounded())
            .await
            .map_err(query_error)
    }

    /// [`Self::bounded_rows`] with the database row each one was decoded from.
    async fn bounded_rows_with_source(
        &self,
        db: &Database<B>,
        auth: Option<&DbAuthContext>,
        limit: i64,
    ) -> async_graphql::Result<Vec<(B::Row, T)>> {
        self.clone()
            .paginate(&PageInput {
                limit: Some(limit),
                offset: Some(0),
            })
            .fetch_rows_with_source(db, auth, PaginationConfig::unbounded())
            .await
            .map_err(query_error)
    }

    async fn check_repository_candidate(
        db: &Database<B>,
        authority: crate::graphql::auth::PolicyAuthority<'_>,
        visibility: &ReadVisibility,
        row: &T,
    ) -> async_graphql::Result<()> {
        if visibility.requires_residual_checks() {
            let call = db.can_read_row_as(
                authority,
                None,
                T::entity_name(),
                T::metadata().read_policy,
                EntityAccessSurface::Repository,
                row,
            );
            let allowed = match authority.policy_clock() {
                Some(clock) => super::super::with_scoped_policy_clock(clock, call).await,
                None => call.await,
            }
            .map_err(crate::graphql::errors::graphql_error_from_callback)?;
            if !allowed {
                return Err(OrmPublicError::forbidden().into_graphql_error());
            }
        }
        Ok(())
    }

    /// A forward keyset connection authorized before LIMIT, count, and probes.
    /// Residual policies must use `fetch_authorized_scan` or legacy exact offsets.
    pub async fn fetch_authorized_keyset(
        self,
        db: &Database<B>,
        ctx: Option<&async_graphql::Context<'_>>,
        auth: Option<&DbAuthContext>,
        page: KeysetPageInput,
    ) -> async_graphql::Result<Connection<T>> {
        self.fetch_authorized_keyset_connection(
            db,
            ctx,
            auth,
            KeysetConnectionInput {
                after: page.after,
                first: page.limit,
                include_total_count: page.include_total_count,
                ..Default::default()
            },
        )
        .await
    }

    /// Bidirectional version of `fetch_authorized_keyset`. A page with a cursor
    /// probes, under the same authorization, for rows on the side the cursor came
    /// from; without one that flag is `false`. Counts are disabled unless
    /// explicitly requested.
    pub async fn fetch_authorized_keyset_connection(
        self,
        db: &Database<B>,
        ctx: Option<&async_graphql::Context<'_>>,
        auth: Option<&DbAuthContext>,
        page: KeysetConnectionInput,
    ) -> async_graphql::Result<Connection<T>> {
        self.fetch_authorized_keyset_connection_with_order(db, ctx, auth, page, None)
            .await
    }

    /// Fetch a forward page using a generated scalar order. The complete primary
    /// key is appended and every order field is authorized before database I/O.
    pub async fn fetch_authorized_keyset_ordered(
        self,
        db: &Database<B>,
        ctx: Option<&async_graphql::Context<'_>>,
        auth: Option<&DbAuthContext>,
        page: KeysetPageInput,
        order: Option<Vec<KeysetOrderColumn>>,
    ) -> async_graphql::Result<Connection<T>> {
        self.fetch_authorized_keyset_connection_with_order(
            db,
            ctx,
            auth,
            KeysetConnectionInput {
                after: page.after,
                first: page.limit,
                include_total_count: page.include_total_count,
                ..Default::default()
            },
            order,
        )
        .await
    }

    /// Bidirectional counterpart with an exact order-bound cursor. Omission
    /// preserves the configured order and its existing cursor encoding.
    pub async fn fetch_authorized_keyset_connection_with_order(
        self,
        db: &Database<B>,
        ctx: Option<&async_graphql::Context<'_>>,
        auth: Option<&DbAuthContext>,
        page: KeysetConnectionInput,
        order: Option<Vec<KeysetOrderColumn>>,
    ) -> async_graphql::Result<Connection<T>> {
        let runtime = order.map(runtime_keyset_order::<T>).transpose()?;
        let (order, fingerprint) = runtime
            .as_ref()
            .map(|(order, fingerprint)| (order.as_slice(), fingerprint.as_str()))
            .unwrap_or((T::KEYSET_ORDER, T::KEYSET_FINGERPRINT));
        if self.has_clock_conflict() {
            return Err(invalid());
        }
        let uses_clock = self.requires_policy_clock()
            || order.iter().any(|c| T::keyset_column_uses_clock(c.column));
        let ctx_clock = ctx.and_then(super::super::policy_clock_from_context);
        let effective_clock = match (self.policy_clock, ctx_clock) {
            (Some(a), Some(b)) if a != b => return Err(invalid()),
            (Some(c), _) | (_, Some(c)) => Some(c),
            (None, None) => None,
        };
        if uses_clock && effective_clock.is_none() {
            return Err(invalid());
        }
        let values_for = |node: &T| -> async_graphql::Result<Vec<KeysetValue>> {
            if runtime.is_none() {
                return node.keyset_values_at(effective_clock);
            }
            order
                .iter()
                .map(|part| {
                    node.keyset_value_for_column_at(part.column, effective_clock)?
                        .ok_or_else(input_error)
                })
                .collect()
        };
        // Only a size the caller asked for can be refused as oversized; an
        // omitted one takes the default and is reduced to the maximum.
        let requested_limit = page.first.or(page.last);
        let page = page
            .validate(PaginationConfig::DEFAULT_LIMIT, i64::MAX)
            .map_err(|e| e.into_graphql_error())?;
        let backward = page.direction == KeysetWindowDirection::Backward;
        let surface = Self::authorize_entity_access(db, ctx).await?;
        let authority = match effective_clock {
            Some(clock) => db.policy_authority().with_policy_clock(clock),
            None => db.policy_authority(),
        };
        let visibility = Self::resolve_read_visibility(db, authority, ctx, surface).await?;
        Self::authorize_keyset_order_fields(db, ctx, order, runtime.is_some(), None).await?;
        if visibility.requires_residual_checks() {
            // A GraphQL Keyset root cannot advance through rows a callback rejects.
            if ctx.is_some() {
                return Err(keyset_read_visibility_refusal());
            }
            if page.include_total_count {
                return Err(invalid());
            }
        }
        if self.requires_in_memory_filtering() {
            return Err(input_error());
        }
        let mut base = self.with_read_visibility(&visibility)?;
        if let Some(clock) = effective_clock {
            base.record_policy_clock(clock);
        }
        let mut resolved_terms = Self::resolve_keyset_terms(order, effective_clock)?;
        base.page = None;
        Self::apply_keyset_order_terms(&mut base, &resolved_terms, false);
        // A per-read maximum set with `with_max_limit` replaces the
        // database's for this page, as it does for `fetch_all`.
        let page_config = db
            .client_pagination_config()
            .with_read_maximum(base.max_limit);
        match (ctx, requested_limit) {
            // A trusted Rust caller: a limit above the maximum is an error,
            // never a shorter page than the caller asked for.
            (None, Some(requested)) => {
                page_config
                    .checked_explicit_limit(requested)
                    .map_err(|error| error.into_graphql_error())?;
            }
            // A GraphQL client: reduced, or refused when the host opted in.
            _ => page_config
                .admit_client_limit(requested_limit)
                .map_err(|error| error.into_graphql_error())?,
        }
        let limit = page_config
            .resolve_page(
                Some(&PageInput {
                    limit: Some(page.limit),
                    offset: Some(0),
                }),
                true,
            )
            .limit
            .unwrap_or(PaginationConfig::DEFAULT_LIMIT)
            .max(1);
        let fingerprint = bind_keyset_fingerprint_with_clock(
            runtime.is_none().then(T::entity_name),
            fingerprint,
            &base.keyset_filter_identities,
            uses_clock.then(|| effective_clock.expect("validated clock above")),
        );
        let fingerprint = fingerprint.as_str();
        let after = page
            .cursor
            .as_deref()
            .map(|cursor| {
                decode_keyset_cursor(cursor, fingerprint, order.len())
                    .map_err(|e| e.into_graphql_error())
            })
            .transpose()?;
        let mut query = if let Some(values) = &after {
            Self::prepare_keyset_bound(db, auth, &mut resolved_terms, values).await?;
            base.clone()
                .keyset_bound(order, &resolved_terms, values, backward, false)?
        } else {
            base.clone()
        };
        let total_count = if page.include_total_count {
            Some(base.count_with_auth(db, auth).await.map_err(query_error)?)
        } else {
            None
        };
        if backward {
            Self::apply_keyset_order_terms(&mut query, &resolved_terms, true);
        }
        let mut rows = query
            .bounded_rows_with_source(db, auth, limit.saturating_add(1))
            .await?;
        for (_, row) in &rows {
            Self::check_repository_candidate(db, authority, &visibility, row).await?;
        }
        let has_more = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        let reader = super::super::query::KeysetRowReader::new::<T, B>(order, &resolved_terms);
        let mut first_position = None;
        let mut page_rows = Vec::with_capacity(rows.len());
        for (source, node) in rows {
            let decoded = values_for(&node)?;
            let position = reader.position::<B>(&source, decoded.clone());
            if first_position.is_none() && after.is_some() {
                first_position = Some(position.clone());
            }
            let cursor_values = super::super::query::readable_cursor_values(&decoded, position);
            page_rows.push((node, cursor_values));
        }
        // Rows on the side the cursor came from. A read without a cursor starts at
        // the end of the order, so nothing it may see comes before it. It also
        // reaches every row by itself, a misplaced `NULL` included.
        let opposite = if let Some(cursor) = after {
            if !has_more {
                base.refuse_unreached_null(db, auth, &resolved_terms, backward)
                    .await?;
            }
            let values = first_position.unwrap_or(cursor);
            Self::prepare_keyset_bound(db, auth, &mut resolved_terms, &values).await?;
            let probe = base.clone().keyset_bound(
                order,
                &resolved_terms,
                &values,
                !backward,
                page_rows.is_empty(),
            )?;
            let found = if visibility.requires_residual_checks() {
                // The row callback has to allow one fixed row: the first in order.
                let rows = probe.bounded_rows(db, auth, 1).await?;
                for row in &rows {
                    Self::check_repository_candidate(db, authority, &visibility, row).await?;
                }
                !rows.is_empty()
            } else {
                // Outward from the page: the row next to it, usually the cursor's, is
                // the first one. Without an order the planner may scan the table.
                let outward = Self::keyset_sorts(&resolved_terms, !backward).collect();
                probe
                    .exists_with_auth(db, auth, outward)
                    .await
                    .map_err(query_error)?
            };
            if !found {
                base.refuse_unreached_null(db, auth, &resolved_terms, !backward)
                    .await?;
            }
            found
        } else {
            false
        };
        if backward {
            page_rows.reverse();
        }
        let (nodes, cursors): (Vec<T>, Vec<Vec<KeysetValue>>) = page_rows.into_iter().unzip();
        let (has_next_page, has_previous_page) = if backward {
            (opposite, has_more)
        } else {
            (has_more, opposite)
        };
        Self::authorize_page_fields(db, ctx, &nodes).await?;
        for node in &nodes {
            Self::authorize_keyset_order_fields(db, ctx, order, runtime.is_some(), Some(node))
                .await?;
        }
        Self::authorize_keyset_order_fields(db, ctx, order, runtime.is_some(), None).await?;
        let edges = nodes
            .into_iter()
            .zip(cursors)
            .map(|(node, values)| Edge {
                cursor: encode_keyset_cursor(fingerprint, values),
                node,
            })
            .collect::<Vec<_>>();
        Ok(Connection {
            page_info: PageInfo {
                has_next_page,
                has_previous_page,
                start_cursor: edges.first().map(|e| e.cursor.clone()),
                end_cursor: edges.last().map(|e| e.cursor.clone()),
                total_count,
            },
            edges,
        })
    }

    /// Scan bounded database batches, advancing past every examined candidate.
    /// Empty visible batches do not establish exhaustion. No exact callback
    /// count is attempted; requesting one fails before fetching rows.
    pub async fn fetch_authorized_scan(
        self,
        db: &Database<B>,
        ctx: Option<&async_graphql::Context<'_>>,
        auth: Option<&DbAuthContext>,
        page: AuthorizedScanInput,
    ) -> async_graphql::Result<AuthorizedScanPage<T>> {
        let surface = Self::authorize_entity_access(db, ctx).await?;
        if self.has_clock_conflict() {
            return Err(invalid());
        }
        let ctx_clock = ctx.and_then(super::super::policy_clock_from_context);
        let resolved_clock = match (self.policy_clock, ctx_clock) {
            (Some(a), Some(b)) if a != b => return Err(invalid()),
            (Some(c), _) | (_, Some(c)) => Some(c),
            (None, None) => None,
        };
        let authority = match resolved_clock {
            Some(clock) => db.policy_authority().with_policy_clock(clock),
            None => db.policy_authority(),
        };
        let visibility = Self::resolve_read_visibility(db, authority, ctx, surface).await?;
        Self::authorize_keyset_order_fields(db, ctx, T::KEYSET_ORDER, false, None).await?;
        let config = db.authorized_scan_config().ok_or_else(invalid)?;
        if config.batch_size == 0 || config.max_scanned_rows == 0 {
            return Err(invalid());
        }
        if self.requires_in_memory_filtering() || page.limit.is_some_and(|n| n <= 0) {
            return Err(input_error());
        }
        if page.include_total_count && visibility.requires_residual_checks() {
            return Err(input_error());
        }
        let page_config = db
            .client_pagination_config()
            .with_read_maximum(self.max_limit);
        if let (None, Some(requested)) = (ctx, page.limit) {
            // A trusted Rust caller's limit is honoured exactly or refused.
            page_config
                .checked_explicit_limit(requested)
                .map_err(|error| error.into_graphql_error())?;
        }
        let limit = page_config
            .resolve_client_page(
                Some(&PageInput {
                    limit: page.limit,
                    offset: Some(0),
                }),
                true,
            )
            .map_err(|error| error.into_graphql_error())?
            .limit
            .unwrap_or(PaginationConfig::DEFAULT_LIMIT)
            .max(1) as usize;
        let binding =
            scan_caller_binding(db, config, ctx, auth, self.scan_cursor_binding.as_ref())?;
        let (page, _) = self
            .scan_authorized_candidates(
                db,
                ctx,
                auth,
                surface,
                Some((visibility, authority)),
                ScanCursors::Scan(config, binding),
                page.after.as_deref(),
                limit,
                page.include_total_count,
            )
            .await?;
        Ok(page)
    }

    /// Fetch one context-bound authorized page for a handwritten resolver or
    /// query builder.
    ///
    /// This is the bounded scan of [`fetch_authorized_scan`](Self::fetch_authorized_scan)
    /// with a continuation that is sealed by the ORM under the service-owned
    /// keys of [`AuthorizedPageConfig`] and accepted only under the
    /// [`AuthorizedPageBinding`] it was issued under. Entity access, read
    /// visibility, row callbacks and field policies are resolved again on
    /// every request, exactly as for a first page: a continuation is a
    /// position, never an authorization. `page_info.status` keeps the
    /// [`ScanStatus`] meanings, and `page_info.total_count` is always absent.
    ///
    /// A continuation issued under a different binding, entity, order, filter
    /// or key, or one that was altered, truncated, is oversized or has
    /// expired, is refused with `CURSOR_INVALID` before any row is read. A
    /// `limit` above `AuthorizedPageConfig::max_page_size` is refused with
    /// `PAGE_LIMIT_EXCEEDED`. Without an installed configuration the call
    /// fails closed with `AUTHORIZATION_MISCONFIGURED`.
    pub async fn fetch_authorized_page(
        self,
        db: &Database<B>,
        ctx: Option<&async_graphql::Context<'_>>,
        auth: Option<&DbAuthContext>,
        request: AuthorizedPageRequest,
    ) -> async_graphql::Result<AuthorizedScanPage<T>> {
        let surface = Self::authorize_entity_access(db, ctx).await?;
        Self::authorize_keyset_order_fields(db, ctx, T::KEYSET_ORDER, false, None).await?;
        let config = db.authorized_page_config().ok_or_else(invalid)?;
        if self.requires_in_memory_filtering() {
            return Err(input_error());
        }
        let limit = config.resolve_limit(request.limit)?;
        let cursors = match request.clock {
            Some(clock_mode) => ScanCursors::PageWithClock(config, &request.binding, clock_mode),
            None => ScanCursors::Page(config, &request.binding),
        };
        let (page, _) = self
            .scan_authorized_candidates(
                db,
                ctx,
                auth,
                surface,
                None,
                cursors,
                request.after.as_deref(),
                limit,
                false,
            )
            .await?;
        Ok(page)
    }

    /// Fetch one context-bound authorized page carrying a server-pinned
    /// [`PolicyClock`] (`gomp2` cursor), returning both the page and the
    /// verified `PolicyClock` under which it was evaluated.
    ///
    /// Requires [`AuthorizedPageRequest::with_pinned_clock`] or
    /// [`AuthorizedPageRequest::with_exact_clock`]; otherwise fails closed with
    /// `AUTHORIZATION_MISCONFIGURED`. On continuation pages, the `gomp2`
    /// cursor is authenticated and validated before `RowPolicy::read_visibility`
    /// or `RowPolicy::can_read_row` is called, and both callbacks receive the
    /// verified [`CursorPolicyClock`] through
    /// [`PolicyAuthority::cursor_policy_clock`](crate::graphql::auth::PolicyAuthority::cursor_policy_clock)
    /// and [`PolicyAuthority::policy_clock`](crate::graphql::auth::PolicyAuthority::policy_clock).
    pub async fn fetch_authorized_page_with_clock(
        self,
        db: &Database<B>,
        ctx: Option<&async_graphql::Context<'_>>,
        auth: Option<&DbAuthContext>,
        request: AuthorizedPageRequest,
    ) -> async_graphql::Result<AuthorizedClockPage<T>> {
        let surface = Self::authorize_entity_access(db, ctx).await?;
        Self::authorize_keyset_order_fields(db, ctx, T::KEYSET_ORDER, false, None).await?;
        let config = db.authorized_page_config().ok_or_else(invalid)?;
        let clock_mode = request.clock.ok_or_else(invalid)?;
        if self.requires_in_memory_filtering() {
            return Err(input_error());
        }
        let limit = config.resolve_limit(request.limit)?;
        let (page, effective_clock) = self
            .scan_authorized_candidates(
                db,
                ctx,
                auth,
                surface,
                None,
                ScanCursors::PageWithClock(config, &request.binding, clock_mode),
                request.after.as_deref(),
                limit,
                false,
            )
            .await?;
        Ok(AuthorizedClockPage {
            nodes: page.nodes,
            page_info: page.page_info,
            policy_clock: effective_clock.ok_or_else(invalid)?,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn scan_authorized_candidates(
        mut self,
        db: &Database<B>,
        ctx: Option<&async_graphql::Context<'_>>,
        auth: Option<&DbAuthContext>,
        surface: EntityAccessSurface,
        pre_resolved: Option<(ReadVisibility, crate::graphql::auth::PolicyAuthority<'_>)>,
        cursors: ScanCursors<'_>,
        after: Option<&str>,
        limit: usize,
        include_total_count: bool,
    ) -> async_graphql::Result<(AuthorizedScanPage<T>, Option<PolicyClock>)> {
        let (batch_size, max_scanned_rows) = cursors.bounds();
        let uses_clock = self.requires_policy_clock()
            || T::KEYSET_ORDER
                .iter()
                .any(|c| T::keyset_column_uses_clock(c.column));
        self.page = None;
        let (mut base, visibility, authority, mut position, effective_clock) = match cursors {
            ScanCursors::PageWithClock(_, _, clock_mode) => {
                if self.has_clock_conflict() {
                    return Err(invalid());
                }
                if let Some(existing) = self.policy_clock
                    && existing != clock_mode.now()
                {
                    return Err(invalid());
                }
                // Authenticate and validate the gomp2 continuation cursor
                // BEFORE exposing its pinned PolicyClock to RowPolicy or
                // executing any database query.
                let (position, cursor_clock) = match after {
                    Some(cursor) => {
                        let (pos, _, cursor_clock) = cursors.decode::<T>(
                            cursor,
                            &self.keyset_filter_identities,
                            Some(clock_mode.now()),
                        )?;
                        (Some(pos), cursor_clock.ok_or_else(invalid)?)
                    }
                    None => (None, CursorPolicyClock::from_first_page(clock_mode.now())),
                };
                let effective = cursor_clock.effective_clock();
                self.apply_verified_policy_clock(effective)?;
                let authority = db.policy_authority().with_cursor_policy_clock(cursor_clock);
                let visibility = Self::resolve_read_visibility(db, authority, ctx, surface).await?;
                let base = self.with_read_visibility(&visibility)?;
                (base, visibility, authority, position, Some(effective))
            }
            ScanCursors::Page(_, _) => {
                let authority = db.policy_authority().without_policy_clock();
                let visibility = Self::resolve_read_visibility(db, authority, ctx, surface).await?;
                let base = self.with_read_visibility(&visibility)?;
                if uses_clock || base.has_clock_conflict() {
                    return Err(invalid());
                }
                let position = after
                    .map(|c| {
                        cursors
                            .decode::<T>(c, &base.keyset_filter_identities, None)
                            .map(|(pos, _, _)| pos)
                    })
                    .transpose()?;
                (base, visibility, authority, position, None)
            }
            ScanCursors::Scan(_, _) => {
                let (visibility, authority) = match pre_resolved {
                    Some(pair) => pair,
                    None => {
                        let authority = db.policy_authority();
                        let visibility =
                            Self::resolve_read_visibility(db, authority, ctx, surface).await?;
                        (visibility, authority)
                    }
                };
                let mut base = self.with_read_visibility(&visibility)?;
                if base.has_clock_conflict() {
                    return Err(invalid());
                }
                // Keep clock resolution identical to `fetch_authorized_scan`:
                // `with_read_visibility` never alters `policy_clock`, so this
                // yields the same clock as `pre_resolved` while also covering
                // any `pre_resolved == None` caller.
                let ctx_clock = ctx.and_then(super::super::policy_clock_from_context);
                let resolved = match (base.policy_clock, ctx_clock) {
                    (Some(a), Some(b)) if a != b => return Err(invalid()),
                    (Some(c), _) | (_, Some(c)) => Some(c),
                    (None, None) => None,
                };
                if uses_clock && resolved.is_none() {
                    return Err(invalid());
                }
                let scan_clock = uses_clock.then(|| resolved.expect("validated clock above"));
                // The continuation is authenticated before any count or row is read.
                let decoded = after
                    .map(|c| cursors.decode::<T>(c, &base.keyset_filter_identities, scan_clock))
                    .transpose()?;
                let (position, effective_clock) = match decoded {
                    Some((pos, pinned_clock, _)) => (Some(pos), pinned_clock.or(scan_clock)),
                    None => (None, scan_clock),
                };
                if let Some(clock) = effective_clock {
                    base.apply_verified_policy_clock(clock)?;
                }
                (base, visibility, authority, position, effective_clock)
            }
        };
        let mut resolved_terms = Self::resolve_keyset_terms(T::KEYSET_ORDER, effective_clock)?;
        let reader =
            super::super::query::KeysetRowReader::new::<T, B>(T::KEYSET_ORDER, &resolved_terms);
        Self::apply_keyset_order_terms(&mut base, &resolved_terms, false);
        let total_count = if include_total_count {
            Some(base.count_with_auth(db, auth).await.map_err(query_error)?)
        } else {
            None
        };
        let mut nodes = Vec::new();
        let mut scanned = 0;
        let status = 'scan: loop {
            let batch_size = batch_size
                .min(max_scanned_rows - scanned)
                .min((limit - nodes.len()).min(u32::MAX as usize) as u32);
            let query = if let Some(values) = &position {
                Self::prepare_keyset_bound(db, auth, &mut resolved_terms, values).await?;
                base.clone()
                    .keyset_bound(T::KEYSET_ORDER, &resolved_terms, values, false, false)?
            } else {
                base.clone()
            };
            let rows = query
                .bounded_rows_with_source(db, auth, i64::from(batch_size))
                .await?;
            let short = rows.len() < batch_size as usize;
            if short && position.is_some() {
                base.refuse_unreached_null_in_scan(
                    db,
                    authority,
                    ctx,
                    auth,
                    &visibility,
                    &resolved_terms,
                )
                .await?;
            }
            // Only the last row examined is a position. Its stored value goes into the
            // next bound or the encrypted continuation, never to the caller.
            if let Some((source, row)) = rows.last() {
                position =
                    Some(reader.position::<B>(source, row.keyset_values_at(effective_clock)?));
            }
            for (_, row) in rows {
                scanned += 1;
                if !visibility.requires_residual_checks()
                    || Self::can_read_candidate(db, authority, ctx, &row).await?
                {
                    nodes.push(row);
                }
            }
            if short {
                break 'scan ScanStatus::Exhausted;
            }
            if nodes.len() == limit {
                break 'scan ScanStatus::PageFull;
            }
            if scanned == max_scanned_rows {
                break 'scan ScanStatus::BudgetExhausted;
            }
        };
        let authorize_fields = async {
            Self::authorize_page_fields(db, ctx, &nodes).await?;
            for node in &nodes {
                Self::authorize_keyset_order_fields(db, ctx, T::KEYSET_ORDER, false, Some(node))
                    .await?;
            }
            Self::authorize_keyset_order_fields(db, ctx, T::KEYSET_ORDER, false, None).await
        };
        match authority.policy_clock() {
            Some(clock) => super::super::with_scoped_policy_clock(clock, authorize_fields).await?,
            None => authorize_fields.await?,
        }
        let continuation = if status == ScanStatus::Exhausted {
            None
        } else {
            Some(cursors.encode::<T>(
                position.ok_or_else(invalid)?,
                &base.keyset_filter_identities,
                effective_clock,
            )?)
        };
        Ok((
            AuthorizedScanPage {
                nodes,
                page_info: ScanPageInfo {
                    status,
                    continuation,
                    total_count,
                },
            },
            effective_clock,
        ))
    }
}
