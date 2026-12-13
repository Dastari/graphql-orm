use super::super::OrmBackend;
use super::super::core::{DbAuthContext, SqlValue};
use super::super::dialect::{DatabaseBackend, SqlDialect};
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
use super::super::{MutationContext, MutationLimit, WriteBackend};
use super::entity_query::EntityQuery;
use super::expressions::{FilterExpression, SelectQuery};
use super::filter_sql::{expression_bind_count, render_filter_expression};
use super::pagination::{PageInput, PaginationConfig, PaginationRequest};
use super::render::{
    SelectLock, render_select_query, render_select_query_inner, render_select_query_locked,
    render_write_decision_select_query,
};
use super::traits::{DatabaseEntity, FromSqlRow, PoolProvider};

/// `base`, or `base` followed by underscores, whichever first names no column
/// of `T` (compared without delimiters and case), for a generated column alias.
fn unused_column_alias<T: DatabaseEntity>(base: &str) -> String {
    let taken = |alias: &str| {
        T::column_names().iter().any(|column| {
            column
                .rsplit('.')
                .next()
                .unwrap_or(column)
                .trim_matches(|c| matches!(c, '[' | ']' | '"' | '`'))
                .eq_ignore_ascii_case(alias)
        })
    };
    let mut alias = base.to_owned();
    while taken(&alias) {
        alias.push('_');
    }
    alias
}

/// The bulk-write candidate keys one read returns; see
/// `EntityQuery::fetch_write_candidate_keys_in_transaction`.
#[derive(Debug)]
pub(crate) struct WriteCandidateKeys {
    /// The keys of the rows that also satisfy the residual in-memory
    /// predicates, in key order.
    pub(crate) keys: Vec<SqlValue>,
    /// The number of rows read.
    pub(crate) read: i64,
}

impl<T, B> EntityQuery<T, B>
where
    T: DatabaseEntity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    B: OrmBackend,
{
    /// The `SELECT` of one page of candidate rows: the SQL filter, the order
    /// with its key tiebreak, and `offset`/`limit` applied in SQL even when
    /// residual in-memory predicates remain.
    fn candidate_select(&self, offset: i64, limit: Option<i64>) -> crate::Result<SelectQuery> {
        let mut query =
            self.build_select_query_with_config(PaginationConfig::unbounded(), false)?;
        query.pagination = (limit.is_some() || offset > 0).then_some(PaginationRequest {
            limit,
            offset: offset.max(0),
        });
        Ok(query)
    }

    /// Decode candidate rows, pairing each with whether it satisfies the
    /// residual in-memory predicates. Rows are never dropped, so a caller can
    /// count every candidate it read.
    fn decode_candidates(&self, rows: &[B::Row]) -> crate::Result<Vec<(T, bool)>> {
        let calendar_today = super::super::CalendarDate::today_utc();
        rows.iter()
            .map(|row| {
                let entity = T::from_row(row)?;
                let matches = self.matches_entity(&entity, calendar_today)?;
                Ok((entity, matches))
            })
            .collect()
    }

    /// Read one page of candidate rows, at most `limit` rows from database
    /// offset `offset`, each with whether it satisfies the residual in-memory
    /// predicates.
    pub(crate) async fn fetch_candidates_with_auth<P>(
        &self,
        provider: &P,
        auth: Option<&DbAuthContext>,
        offset: i64,
        limit: Option<i64>,
    ) -> crate::Result<Vec<(T, bool)>>
    where
        P: PoolProvider<B> + ?Sized,
    {
        let rendered = render_select_query(B::DIALECT, &self.candidate_select(offset, limit)?);
        let rows =
            B::fetch_rows_with_auth(provider.pool(), &rendered.sql, &rendered.values, auth).await?;
        provider.observe_read(&rendered.sql, rows.len());
        self.decode_candidates(&rows)
    }

    /// [`Self::fetch_candidates_with_auth`] on a pinned transaction.
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    pub(crate) async fn fetch_candidates_in_transaction(
        &self,
        context: &mut MutationContext<'_, B>,
        offset: i64,
        limit: Option<i64>,
        byte_budget: Option<&mut usize>,
    ) -> crate::Result<Vec<(T, bool)>>
    where
        B: WriteBackend,
    {
        let selection = self.candidate_select(offset, limit)?;
        let rendered = render_select_query(B::DIALECT, &selection);
        let expected = if let Some(remaining) = byte_budget {
            Some(Self::preflight_candidate_window(context, selection, remaining).await?)
        } else {
            None
        };
        if expected == Some(0) {
            return Ok(Vec::new());
        }
        let rows = context
            .fetch_read_rows(&rendered.sql, &rendered.values)
            .await?;
        if expected.is_some_and(|expected| rows.len() != expected) {
            return Err(Self::payload_budget_error());
        }
        self.decode_candidates(&rows)
    }

    /// Preflight the whole candidate range a residual page can inspect before
    /// any payload or row callback. A callback may deny any row, so the range
    /// extends to the scan ceiling and its look-ahead row, or to exhaustion.
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    pub(crate) async fn preflight_candidate_scan(
        &self,
        context: &mut MutationContext<'_, B>,
        scan_budget: Option<i64>,
        remaining: &mut usize,
    ) -> crate::Result<()>
    where
        B: WriteBackend,
    {
        const LENGTH_PAGE_ROWS: i64 = 128;
        let maximum = scan_budget.map(|rows| rows.max(0).saturating_add(1));
        let mut offset = 0_i64;
        while maximum.is_none_or(|maximum| offset < maximum) {
            let limit = maximum.map_or(LENGTH_PAGE_ROWS, |maximum| {
                (maximum - offset).min(LENGTH_PAGE_ROWS)
            });
            let selection = self.candidate_select(offset, Some(limit))?;
            let count = Self::preflight_candidate_window(context, selection, remaining).await?;
            if count < limit as usize {
                break;
            }
            offset = offset
                .checked_add(limit)
                .ok_or_else(Self::payload_budget_error)?;
        }
        Ok(())
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    fn payload_budget_error() -> sqlx::Error {
        use crate::graphql::errors::{OrmErrorCode, OrmPublicError, sqlx_error_from_public};

        sqlx_error_from_public(OrmPublicError::new(OrmErrorCode::InternalError))
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    async fn preflight_candidate_window(
        context: &mut MutationContext<'_, B>,
        mut selection: SelectQuery,
        remaining: &mut usize,
    ) -> crate::Result<usize>
    where
        B: WriteBackend,
    {
        let lengths = selection
            .columns
            .iter()
            .map(|projection| {
                // Wrap the normal expression in a scalar SELECT so a projected
                // alias (such as the GeoJSON column alias) stays valid SQL.
                match B::DIALECT {
                    DatabaseBackend::Sqlite => Ok(format!(
                        "COALESCE(length(CAST((SELECT {projection}) AS BLOB)), 0)"
                    )),
                    DatabaseBackend::Postgres => Ok(format!(
                        "COALESCE(octet_length(CAST((SELECT {projection}) AS TEXT)), 0)::bigint"
                    )),
                    // Count raw bytes (including binary payloads) and bound
                    // UTF-8 decoding by four bytes per UTF-16 code unit.
                    DatabaseBackend::Mssql => Ok(format!(
                        "COALESCE(CAST(DATALENGTH((SELECT {projection})) AS BIGINT), 0) + 2 * COALESCE(DATALENGTH(CONVERT(NVARCHAR(MAX), (SELECT {projection}))), 0)"
                    )),
                    _ => Err(Self::payload_budget_error()),
                }
            })
            .collect::<crate::Result<Vec<_>>>()?
            .join(" + ");
        selection.columns = vec![format!("CAST(({lengths}) AS BIGINT) AS row_bytes")];
        let sizes_query = render_select_query(B::DIALECT, &selection);
        let sizes = context
            .fetch_read_rows(&sizes_query.sql, &sizes_query.values)
            .await?;
        for row in &sizes {
            let bytes = usize::try_from(B::try_get_i64(row, "row_bytes")?)
                .map_err(|_| Self::payload_budget_error())?;
            *remaining = remaining
                .checked_sub(std::mem::size_of::<T>())
                .and_then(|remaining| remaining.checked_sub(bytes))
                .ok_or_else(Self::payload_budget_error)?;
        }
        Ok(sizes.len())
    }

    /// Execute a generated keyset window using the entity's configured order.
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    #[doc(hidden)]
    pub async fn __fetch_keyset_window_in_transaction(
        context: &mut MutationContext<'_, B>,
        filter: &impl super::traits::DatabaseFilter,
        clock: Option<super::super::PolicyClock>,
        cursor: Option<&[crate::graphql::pagination::KeysetValue]>,
        direction: crate::graphql::pagination::KeysetWindowDirection,
        fetch: i64,
        include_total_count: bool,
    ) -> Result<(Vec<T>, Option<i64>), crate::graphql::errors::OrmPublicError>
    where
        B: WriteBackend,
        T: super::super::AuthorizedKeysetEntity,
    {
        use crate::graphql::errors::{OrmErrorCode, OrmPublicError};
        use crate::graphql::pagination::KeysetWindowDirection;

        let order = T::KEYSET_ORDER;
        context.validate_keyset_order(order)?;
        if filter.requires_in_memory_filtering(B::DIALECT) {
            return Err(OrmPublicError::new(OrmErrorCode::InvalidInput));
        }
        let mut query = Self::new();
        if let Some(clock) = clock {
            query = query.with_policy_clock(clock);
        }
        query = query.filter(filter);
        let total_count = if include_total_count {
            Some(
                query
                    .count_with_visibility_in_transaction(context, None)
                    .await?,
            )
        } else {
            None
        };
        let backward = direction == KeysetWindowDirection::Backward;
        let resolved_terms = order
            .iter()
            .map(|part| {
                if let Some((expr, binds, nullable)) =
                    T::render_derived_keyset_column(B::DIALECT, part.column, clock).map_err(
                        |_| OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured),
                    )?
                {
                    Ok(super::keyset::ResolvedKeysetTerm {
                        expr,
                        binds,
                        nulls_kind: super::keyset::KeysetTermNulls::derived(nullable),
                        direction: part.direction,
                        nulls: part.nulls,
                        is_derived: true,
                        mssql_keyset_cast: None,
                    })
                } else {
                    Ok(super::keyset::ResolvedKeysetTerm::physical_for::<T>(*part))
                }
            })
            .collect::<Result<Vec<_>, OrmPublicError>>()?;
        let unbounded = cursor.is_some().then(|| query.clone());
        if let Some(values) = cursor {
            if let Some(check) = super::keyset::build_mssql_non_unicode_roundtrip_check(
                B::DIALECT,
                &resolved_terms,
                &[values],
            )? {
                let check_rows = context.fetch_read_rows(&check.sql, &check.binds).await?;
                super::keyset::verify_mssql_roundtrip_rows::<B>(&check_rows, &check.columns)?;
            }
            let binds_cursor = super::keyset::bind_entity_keyset_cursor::<T, B>(order, values)?;
            let (predicate, binds) = super::keyset::render_keyset_bound_terms(
                B::DIALECT,
                &resolved_terms,
                &binds_cursor,
                query.values.len() + 1,
                backward,
                false,
            )?;
            query = query.where_values(&predicate, binds);
        }
        query.order_clauses.clear();
        query.order_values.clear();
        for term in &resolved_terms {
            let sort = if backward {
                term.reversed().to_sort_expression()
            } else {
                term.to_sort_expression()
            };
            query.order_clauses.push(sort.clause);
            query.order_values.push(sort.values);
        }
        let rendered = query
            .paginate(&PageInput {
                limit: Some(fetch),
                offset: Some(0),
            })
            .render_select_with_config(PaginationConfig::unbounded(), false)?;
        let raw_rows = context
            .fetch_read_rows(&rendered.sql, &rendered.values)
            .await?;
        let page_len = usize::try_from(fetch.saturating_sub(1).max(0)).unwrap_or(0);
        let mut rows = Vec::with_capacity(raw_rows.len());
        let mut checked_values = Vec::with_capacity(page_len.min(raw_rows.len()));
        for (index, raw) in raw_rows.into_iter().enumerate() {
            let entity = T::from_row(&raw)?;
            if index < page_len {
                let values = entity
                    .keyset_values_at(clock)
                    .map_err(|_| OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured))?;
                super::keyset::validate_entity_keyset_row::<T, B>(
                    &raw,
                    order,
                    &resolved_terms,
                    &values,
                )?;
                checked_values.push(values);
            }
            rows.push(entity);
        }
        if !checked_values.is_empty() {
            let slices: Vec<&[crate::graphql::pagination::KeysetValue]> =
                checked_values.iter().map(Vec::as_slice).collect();
            if let Some(check) = super::keyset::build_mssql_non_unicode_roundtrip_check(
                B::DIALECT,
                &resolved_terms,
                &slices,
            )? {
                let check_rows = context.fetch_read_rows(&check.sql, &check.binds).await?;
                super::keyset::verify_mssql_roundtrip_rows::<B>(&check_rows, &check.columns)?;
            }
        }
        // See `refuse_unreached_null`: the same check on this transaction.
        if (rows.len() as i64) < fetch
            && let Some(unbounded) = unbounded
            && let Some(predicate) =
                super::keyset::unreached_null_predicate(B::DIALECT, &resolved_terms, backward)
        {
            let unreached = unbounded
                .where_values(&predicate, Vec::new())
                .render_exists(Vec::new())?;
            let unreached = context
                .fetch_read_rows(&unreached.sql, &unreached.values)
                .await?;
            if !unreached.is_empty() {
                return Err(super::keyset::null_in_not_null_column().into());
            }
        }
        Ok((rows, total_count))
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    #[doc(hidden)]
    pub async fn fetch_all_in_transaction(
        &self,
        context: &mut MutationContext<'_, B>,
    ) -> crate::Result<Vec<T>>
    where
        B: WriteBackend,
    {
        context.transaction_mode().require_write()?;
        self.fetch_read_query_in_transaction(context).await
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    pub(crate) async fn fetch_read_query_in_transaction(
        &self,
        context: &mut MutationContext<'_, B>,
    ) -> crate::Result<Vec<T>>
    where
        B: WriteBackend,
    {
        // In-transaction callers resolve their page before this call (against
        // the database's configuration, or as an internal `bound + 1`
        // look-ahead), so the page is applied exactly rather than re-clamped.
        let pagination = PaginationConfig::unbounded();
        let rendered = self.render_select_with_config(pagination, false)?;
        let rows = context
            .fetch_read_rows(&rendered.sql, &rendered.values)
            .await?;
        self.apply_in_memory_filtering(rows, pagination, false)
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    pub(crate) async fn fetch_one_in_write_transaction(
        &self,
        transaction: &mut B::Transaction<'_>,
    ) -> crate::Result<Option<T>>
    where
        B: WriteBackend,
    {
        let pagination = PaginationConfig::unbounded();
        let rendered = self.render_select_with_config(pagination, false)?;
        let rows =
            B::fetch_rows_in_transaction(transaction, &rendered.sql, &rendered.values).await?;
        Ok(self
            .apply_in_memory_filtering(rows, pagination, false)?
            .into_iter()
            .next())
    }

    /// Fetch rows used to authorize a subsequent mutation while acquiring the
    /// backend's portable write-decision lock on the same pinned transaction.
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    #[doc(hidden)]
    pub async fn fetch_all_for_write_in_transaction(
        &self,
        context: &mut MutationContext<'_, B>,
    ) -> crate::Result<Vec<T>>
    where
        B: WriteBackend,
    {
        let pagination = PaginationConfig::unbounded();
        let rendered = render_write_decision_select_query(
            B::DIALECT,
            &self.build_select_query_with_config(pagination, false)?,
        );
        let rows = context.fetch_rows(&rendered.sql, &rendered.values).await?;
        self.apply_in_memory_filtering(rows, pagination, false)
    }

    /// Fetch at most one write-decision row on the pinned transaction.
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    #[doc(hidden)]
    pub async fn fetch_one_for_write_in_transaction(
        &self,
        context: &mut MutationContext<'_, B>,
    ) -> crate::Result<Option<T>>
    where
        B: WriteBackend,
    {
        Ok(self
            .fetch_all_for_write_in_transaction(context)
            .await?
            .into_iter()
            .next())
    }

    /// Fetch one page of write-decision candidates for a generated bulk write:
    /// at most `limit` rows from database offset `offset`, ordered by the
    /// complete primary key, each with whether it satisfies the residual
    /// in-memory predicates.
    ///
    /// The page is limited in SQL even when residual predicates remain, so a
    /// caller never materializes more candidates than it asked for, and the
    /// primary-key order makes the limit portable and the lock order
    /// deterministic.
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    pub(crate) async fn fetch_write_candidates_in_transaction(
        &self,
        context: &mut MutationContext<'_, B>,
        offset: i64,
        limit: i64,
    ) -> crate::Result<Vec<(T, bool)>>
    where
        B: WriteBackend,
    {
        let mut query = self.clone();
        query.order_clauses = vec![
            T::PRIMARY_KEYS
                .iter()
                .map(|column| B::DIALECT.quote_identifier_path(column))
                .collect::<Vec<_>>()
                .join(", "),
        ];
        query.order_values = Vec::new();
        let rendered = render_write_decision_select_query(
            B::DIALECT,
            &query.candidate_select(offset, Some(limit.max(0)))?,
        );
        let rows = context.fetch_rows(&rendered.sql, &rendered.values).await?;
        context
            .policy_database()
            .observe_read(&rendered.sql, rows.len());
        query.decode_candidates(&rows)
    }

    /// SQL Server: the index a snapshot-selected bulk write locks its
    /// candidates through, delimited, or `None` when the write must keep the
    /// single serializable `UPDLOCK, HOLDLOCK` read. All of these must hold:
    ///
    /// - the database has `READ_COMMITTED_SNAPSHOT` on, so the candidate read
    ///   and its validation are each one consistent snapshot that takes no
    ///   lock (with it off, a read committed read is neither);
    /// - the entity's table is a base table (not a view, whose underlying
    ///   table's locking this check cannot see);
    /// - the table has an enabled, unfiltered unique index whose only key
    ///   column is the entity's key. The lock and the check are forced onto
    ///   it, so each seek finds at most one row and takes no key-range lock;
    ///   a non-unique index would range-lock the next key, and no index at
    ///   all leaves no seek;
    /// - every index of the table allows row locks (otherwise a page lock
    ///   covers the neighbouring rows);
    /// - the key column has a type the ORM's bound key value seeks on without
    ///   converting the column (`uniqueidentifier`, a Unicode string or an
    ///   integer). A `char` or `varchar` key is converted to compare with the
    ///   ORM's Unicode parameter, so seeks on it (including the generated
    ///   per-row writes) may become scans.
    ///
    /// A table the session cannot see in the catalog keeps the single read.
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    pub(crate) async fn snapshot_write_candidates_key_index(
        context: &mut MutationContext<'_, B>,
    ) -> crate::Result<Option<String>>
    where
        B: WriteBackend,
    {
        if B::DIALECT != DatabaseBackend::Mssql || T::PRIMARY_KEYS.len() != 1 {
            return Ok(None);
        }
        const ELIGIBILITY: &str = "SELECT CAST(d.is_read_committed_snapshot_on AS BIGINT) AS rcsi, \
             CAST(CASE WHEN OBJECTPROPERTY(OBJECT_ID(@P1), 'IsUserTable') = 1 THEN 1 ELSE 0 END AS BIGINT) AS base_table, \
             CAST(CASE WHEN EXISTS (SELECT 1 FROM sys.indexes AS i \
                 WHERE i.object_id = OBJECT_ID(@P1) AND i.allow_row_locks = 0) THEN 1 ELSE 0 END AS BIGINT) AS page_locked, \
             (SELECT TOP (1) QUOTENAME(i.name) FROM sys.indexes AS i \
                 WHERE i.object_id = OBJECT_ID(@P1) AND i.is_unique = 1 AND i.is_disabled = 0 \
                 AND i.is_hypothetical = 0 AND i.has_filter = 0 \
                 AND (SELECT COUNT(*) FROM sys.index_columns AS ic \
                     WHERE ic.object_id = i.object_id AND ic.index_id = i.index_id AND ic.key_ordinal > 0) = 1 \
                 AND EXISTS (SELECT 1 FROM sys.index_columns AS ic \
                     JOIN sys.columns AS c ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
                     WHERE ic.object_id = i.object_id AND ic.index_id = i.index_id \
                     AND ic.key_ordinal = 1 AND c.name = @P2) \
                 ORDER BY i.index_id) AS key_index, \
             (SELECT TYPE_NAME(c.system_type_id) FROM sys.columns AS c \
                 WHERE c.object_id = OBJECT_ID(@P1) AND c.name = @P2) AS key_type \
             FROM sys.databases AS d WHERE d.database_id = DB_ID()";
        let table = B::DIALECT
            .render_identifier_path(T::TABLE_NAME)
            .into_owned();
        let key = T::PRIMARY_KEY
            .trim_matches(|c| matches!(c, '[' | ']' | '"'))
            .to_owned();
        let rows = context
            .fetch_rows(
                ELIGIBILITY,
                &[SqlValue::String(table), SqlValue::String(key)],
            )
            .await?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        let seekable_key = B::try_get_optional_string(row, "key_type")?.is_some_and(|key_type| {
            matches!(
                key_type.as_str(),
                "uniqueidentifier"
                    | "nvarchar"
                    | "nchar"
                    | "bigint"
                    | "int"
                    | "smallint"
                    | "tinyint"
            )
        });
        let eligible = B::try_get_i64(row, "rcsi")? == 1
            && B::try_get_i64(row, "base_table")? == 1
            && B::try_get_i64(row, "page_locked")? == 0
            && seekable_key;
        Ok(if eligible {
            B::try_get_optional_string(row, "key_index")?
        } else {
            None
        })
    }

    /// Read every bulk-write candidate key in one statement, without a write
    /// lock: the rows the query's SQL filter selects, at most `limit` of them,
    /// in key order, read committed (see [`SelectLock::MssqlReadCommitted`]),
    /// which with `READ_COMMITTED_SNAPSHOT` on reads one consistent snapshot.
    ///
    /// Returns the keys of the rows that also satisfy the residual in-memory
    /// predicates, and the number of rows read. Only for an entity with a
    /// single-column key.
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    pub(crate) async fn fetch_write_candidate_keys_in_transaction(
        &self,
        context: &mut MutationContext<'_, B>,
        limit: Option<i64>,
        key_value: fn(&T) -> SqlValue,
    ) -> crate::Result<WriteCandidateKeys>
    where
        B: WriteBackend,
    {
        let mut query = self.clone();
        query.order_clauses = vec![B::DIALECT.quote_identifier_path(T::PRIMARY_KEY)];
        query.order_values = Vec::new();
        let rendered = render_select_query_locked(
            B::DIALECT,
            &query.candidate_select(0, limit.map(|limit| limit.max(0)))?,
            SelectLock::MssqlReadCommitted,
        );
        let rows = context.fetch_rows(&rendered.sql, &rendered.values).await?;
        context
            .policy_database()
            .observe_read(&rendered.sql, rows.len());
        let candidates = query.decode_candidates(&rows)?;
        Ok(WriteCandidateKeys {
            read: i64::try_from(candidates.len()).unwrap_or(i64::MAX),
            keys: candidates
                .iter()
                .filter(|(_, matches)| *matches)
                .map(|(row, _)| key_value(row))
                .collect(),
        })
    }

    /// SQL Server: lock the rows with the given single-column keys for a write
    /// decision, in key order, each with whether it still satisfies the
    /// query's SQL filter and residual in-memory predicates.
    ///
    /// Each chunk of keys takes two statements, and neither reads, locks or
    /// waits on a row of the table outside those keys, whatever the filter:
    ///
    /// 1. The lock: `WITH (XLOCK, FORCESEEK)` on `key_index`, a unique index
    ///    whose only key column is the key (see
    ///    [`Self::snapshot_write_candidates_key_index`]), with a `WHERE` that
    ///    names only the key, so the only access path is a seek on those keys. It runs
    ///    read committed (set inside its own batch, which restores the
    ///    transaction's level when it ends): at `SERIALIZABLE`, a multi-key
    ///    seek takes key-range locks that reach the next key, which may be a
    ///    hidden row, even under a `READCOMMITTED` table hint. A key that no
    ///    longer exists returns nothing and locks nothing. The exclusive
    ///    locks are held until the transaction ends, so no locking reader can
    ///    read these rows, and act on them, before the write commits.
    /// 2. The check: at the transaction's own isolation, one singleton seek
    ///    per locked key (`CROSS APPLY`), which evaluates the filter on the
    ///    locked row. Every key exists and is held, so the seeks take key
    ///    locks only, and anything else the filter reads (a related table, a
    ///    policy table) is read and locked as the transaction's isolation
    ///    requires, as in the single locking read.
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    pub(crate) async fn lock_write_candidates_by_key_in_transaction(
        &self,
        context: &mut MutationContext<'_, B>,
        keys: &[SqlValue],
        key_index: &str,
        key_value: fn(&T) -> SqlValue,
    ) -> crate::Result<Vec<(T, bool)>>
    where
        B: WriteBackend,
    {
        /// Bind parameters a statement may use, below SQL Server's 2,100.
        const MAX_BINDS: usize = 2_000;
        let dialect = B::DIALECT;
        if dialect != DatabaseBackend::Mssql {
            return Err(sqlx::Error::Protocol(
                "key-locked write candidates are read on SQL Server only".to_owned(),
            ));
        }
        let filter = self.validated_filter()?;
        let key_column = dialect.quote_identifier_path(T::PRIMARY_KEY);
        let table = dialect.render_identifier_path(T::TABLE_NAME);
        let columns = T::column_names().join(", ");
        let seek = format!("XLOCK, FORCESEEK({key_index}({key_column}))");
        // The re-check's column must not collide with a column of the table.
        let still_matches = unused_column_alias::<T>("__gom_still_matches");
        // The caller's binds and those of any attached policy.
        let filter_binds = filter.as_ref().map_or(0, expression_bind_count);
        let chunk = MAX_BINDS.saturating_sub(filter_binds).clamp(1, 500);
        let placeholders = |first: usize, count: usize| {
            (first..first + count)
                .map(|index| dialect.placeholder(index))
                .collect::<Vec<_>>()
        };
        let mut locked = Vec::with_capacity(keys.len());
        for keys in keys.chunks(chunk) {
            let lock = format!(
                "SET TRANSACTION ISOLATION LEVEL READ COMMITTED; \
                 SELECT {columns} FROM {table} WITH ({seek}) \
                 WHERE {key_column} IN ({})",
                placeholders(1, keys.len()).join(", ")
            );
            let rows = context.fetch_rows(&lock, keys).await?;
            context.policy_database().observe_read(&lock, rows.len());
            let held = rows
                .iter()
                .map(|row| T::from_row(row).map(|row| key_value(&row)))
                .collect::<crate::Result<Vec<_>>>()?;
            if held.is_empty() {
                continue;
            }

            let mut values = Vec::with_capacity(filter_binds + held.len());
            let mut next_index = 1usize;
            let recheck = filter
                .as_ref()
                .map(|filter| {
                    render_filter_expression(dialect, filter, &mut next_index, &mut values)
                })
                .filter(|sql| !sql.is_empty())
                .unwrap_or_else(|| "1 = 1".to_owned());
            let key_rows = placeholders(next_index, held.len())
                .into_iter()
                .map(|placeholder| format!("({placeholder})"))
                .collect::<Vec<_>>()
                .join(", ");
            values.extend(held);
            let check = format!(
                "SELECT __gom_locked.* FROM (VALUES {key_rows}) AS __gom_keys(__gom_key) \
                 CROSS APPLY (SELECT {columns}, \
                 CASE WHEN {recheck} THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS {still_matches} \
                 FROM {table} WITH ({seek}) WHERE {key_column} = __gom_keys.__gom_key) AS __gom_locked \
                 ORDER BY __gom_locked.{key_column}"
            );
            let rows = context.fetch_rows(&check, &values).await?;
            context.policy_database().observe_read(&check, rows.len());
            for (row, (entity, residual)) in rows.iter().zip(self.decode_candidates(&rows)?) {
                let still_matches = B::try_get_i64(row, &still_matches)? == 1;
                locked.push((entity, residual && still_matches));
            }
        }
        Ok(locked)
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    #[doc(hidden)]
    pub async fn fetch_bounded_mutation_sentinel_in_transaction(
        &self,
        context: &mut MutationContext<'_, B>,
        limit: MutationLimit,
    ) -> crate::Result<Vec<T>>
    where
        B: WriteBackend,
    {
        self.fetch_bounded_sentinel_in_transaction(context, limit, true)
            .await
    }

    /// Read a bounded set-delete selection at the transaction's state-machine
    /// isolation. PostgreSQL serializability detects concurrent changes to
    /// deleted rows without requiring the caller to pass an UPDATE RLS policy.
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    pub(crate) async fn fetch_set_delete_sentinel_in_transaction(
        &self,
        context: &mut MutationContext<'_, B>,
        limit: MutationLimit,
    ) -> crate::Result<Vec<T>>
    where
        B: WriteBackend,
    {
        self.fetch_bounded_sentinel_in_transaction(
            context,
            limit,
            B::DIALECT == DatabaseBackend::Mssql,
        )
        .await
    }

    /// The bounded selection of a retention purge.
    ///
    /// It takes no row locks. PostgreSQL returns a row from
    /// `SELECT ... FOR UPDATE` only when it passes the table's `UPDATE`
    /// policy, and an append-only entity under row-level security declares
    /// none, so a locking selection would see no rows. The purge does not need
    /// the lock: an append-only row cannot be updated, only another retention
    /// purge can delete it, a retention transaction is serializable on
    /// PostgreSQL, and the purge refuses when the number of deleted rows
    /// differs from the number selected.
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    pub(crate) async fn fetch_retention_sentinel_in_transaction(
        &self,
        context: &mut MutationContext<'_, B>,
        limit: MutationLimit,
    ) -> crate::Result<Vec<T>>
    where
        B: WriteBackend,
    {
        self.fetch_bounded_sentinel_in_transaction(context, limit, false)
            .await
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    async fn fetch_bounded_sentinel_in_transaction(
        &self,
        context: &mut MutationContext<'_, B>,
        limit: MutationLimit,
        lock_rows: bool,
    ) -> crate::Result<Vec<T>>
    where
        B: WriteBackend,
    {
        if self.requires_in_memory_filtering() {
            return Err(crate::graphql::errors::sqlx_error_from_public(
                crate::graphql::errors::OrmPublicError::new(
                    crate::graphql::errors::OrmErrorCode::InvalidInput,
                )
                .with_internal(
                    "bounded mutations require a filter rendered completely by the database",
                ),
            ));
        }

        let sentinel_limit = i64::from(limit.get()).checked_add(1).ok_or_else(|| {
            crate::graphql::errors::sqlx_error_from_public(
                crate::graphql::errors::OrmPublicError::new(
                    crate::graphql::errors::OrmErrorCode::InternalError,
                )
                .with_internal("bounded mutation sentinel limit overflow"),
            )
        })?;
        let mut query = self.clone();
        query.order_clauses = vec![
            T::PRIMARY_KEYS
                .iter()
                .map(|column| B::DIALECT.quote_identifier_path(column))
                .collect::<Vec<_>>()
                .join(", "),
        ];
        // The replaced ordering binds nothing: drop the values of the
        // ordering it replaces.
        query.order_values = Vec::new();
        query.page = Some(PageInput {
            limit: Some(sentinel_limit),
            offset: Some(0),
        });
        let pagination = PaginationConfig::unbounded();
        let rendered = render_select_query_inner(
            B::DIALECT,
            &query.build_select_query_with_config(pagination, false)?,
            lock_rows,
        );
        let rows = context.fetch_rows(&rendered.sql, &rendered.values).await?;
        query.apply_in_memory_filtering(rows, pagination, false)
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    #[doc(hidden)]
    pub async fn fetch_one_in_transaction(
        &self,
        context: &mut MutationContext<'_, B>,
    ) -> crate::Result<Option<T>>
    where
        B: WriteBackend,
    {
        Ok(self
            .fetch_all_in_transaction(context)
            .await?
            .into_iter()
            .next())
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    #[doc(hidden)]
    pub async fn count_in_transaction(
        &self,
        context: &mut MutationContext<'_, B>,
    ) -> crate::Result<i64>
    where
        B: WriteBackend,
    {
        context.transaction_mode().require_write()?;
        self.count_with_visibility_in_transaction(context, None)
            .await
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    pub(crate) async fn count_with_visibility_in_transaction(
        &self,
        context: &mut MutationContext<'_, B>,
        visibility: Option<&FilterExpression>,
    ) -> crate::Result<i64>
    where
        B: WriteBackend,
    {
        if self.requires_in_memory_filtering() {
            if visibility.is_some() {
                return Err(sqlx::Error::Protocol(
                    "SQL-authorized counts require database-visible query filters".to_string(),
                ));
            }
            let mut query = self.clone();
            query.page = None;
            return Ok(query.fetch_read_query_in_transaction(context).await?.len() as i64);
        }
        // The policy is attached before the statement is built, so the
        // caller's clauses are validated beside it rather than passed
        // through and joined to it afterwards.
        let mut policed = self.clone();
        if let Some(predicate) = visibility {
            policed.attach_policy(predicate.clone());
        }
        let mut query = policed.build_select_query()?;
        query.count_only = true;
        query.pagination = None;
        query.sorts.clear();
        let rendered = render_select_query(B::DIALECT, &query);
        let rows = context
            .fetch_read_rows(&rendered.sql, &rendered.values)
            .await?;
        let row = rows.first().ok_or(sqlx::Error::RowNotFound)?;
        B::try_get_i64(row, "count")
    }
}
