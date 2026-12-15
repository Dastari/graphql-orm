use super::super::dialect::{DatabaseBackend, SqlDialect, current_backend};
use super::aggregate::AggregateQuery;
use super::expressions::{
    DeleteQuery, FilterExpression, RenderedQuery, SelectQuery, SortExpression,
};
use super::filter_sql::render_filter_expression;
use super::pagination::PaginationRequest;

/// How a rendered `SELECT` locks the rows of its table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectLock {
    /// The read takes the transaction's ordinary locks.
    None,
    /// The backend's write-decision lock: `FOR UPDATE` on PostgreSQL,
    /// `WITH (UPDLOCK, HOLDLOCK)` on SQL Server.
    WriteDecision,
    /// SQL Server: a read committed read of the table inside a stricter
    /// transaction, `WITH (READCOMMITTED)`. It holds no lock on the rows it
    /// reads, and reads the committed version of a row without locking it when
    /// the database has `READ_COMMITTED_SNAPSHOT` on. Other backends render no
    /// hint.
    MssqlReadCommitted,
}

pub(super) fn render_select_query_inner(
    dialect: DatabaseBackend,
    query: &SelectQuery,
    write_decision: bool,
) -> RenderedQuery {
    render_select_query_locked(
        dialect,
        query,
        if write_decision {
            SelectLock::WriteDecision
        } else {
            SelectLock::None
        },
    )
}

pub(super) fn render_select_query_locked(
    dialect: DatabaseBackend,
    query: &SelectQuery,
    lock: SelectLock,
) -> RenderedQuery {
    render_select_query_parts(
        dialect,
        query.table,
        &query.columns,
        query.filter.as_ref(),
        &query.sorts,
        query.pagination.as_ref(),
        query.count_only,
        lock,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_select_query_parts<S: AsRef<str>>(
    dialect: DatabaseBackend,
    table: &str,
    columns: &[S],
    filter: Option<&FilterExpression>,
    sorts: &[SortExpression],
    pagination: Option<&PaginationRequest>,
    count_only: bool,
    lock: SelectLock,
) -> RenderedQuery {
    let write_decision = lock == SelectLock::WriteDecision;
    // SQL Server rejects `FETCH NEXT 0 ROWS`; `TOP (0)` is its empty page.
    let mssql_empty_page = dialect == DatabaseBackend::Mssql
        && !count_only
        && pagination.is_some_and(|page| page.limit.is_some_and(|limit| limit <= 0));
    let mut sql = String::with_capacity(64 + table.len() + columns.len() * 12);
    sql.push_str("SELECT ");
    if count_only {
        sql.push_str(dialect.count_projection());
    } else {
        if mssql_empty_page {
            sql.push_str("TOP (0) ");
        }
        for (index, column) in columns.iter().enumerate() {
            if index > 0 {
                sql.push_str(", ");
            }
            sql.push_str(column.as_ref());
        }
    }
    sql.push_str(" FROM ");
    let table = dialect.render_identifier_path(table);
    sql.push_str(&table);
    match (lock, dialect) {
        (SelectLock::WriteDecision, DatabaseBackend::Mssql) => {
            sql.push_str(" WITH (UPDLOCK, HOLDLOCK)");
        }
        (SelectLock::MssqlReadCommitted, DatabaseBackend::Mssql) => {
            sql.push_str(" WITH (READCOMMITTED)");
        }
        _ => {}
    }
    let mut values = Vec::new();
    let mut next_index = 1usize;

    if let Some(filter) = filter {
        let where_sql = render_filter_expression(dialect, filter, &mut next_index, &mut values);
        if !where_sql.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&where_sql);
        }
    }

    if !count_only && !sorts.is_empty() {
        sql.push_str(" ORDER BY ");
        for (index, sort) in sorts.iter().enumerate() {
            if index > 0 {
                sql.push_str(", ");
            }
            let rendered = dialect.normalize_sql_cow(&sort.clause, next_index);
            next_index += sort.values.len();
            values.extend(sort.values.iter().cloned());
            sql.push_str(&rendered);
        }
    }

    if !count_only
        && !mssql_empty_page
        && let Some(page) = pagination
    {
        if dialect == DatabaseBackend::Mssql && sorts.is_empty() {
            sql.push_str(" ORDER BY (SELECT 1)");
        }
        sql.push_str(&dialect.render_pagination(page.limit, page.offset));
    }

    if write_decision && dialect == DatabaseBackend::Postgres {
        sql.push_str(" FOR UPDATE");
    }

    RenderedQuery { sql, values }
}

/// Render a `SELECT` for `dialect`, with the bind values in placeholder order.
/// Column strings in `query.columns` are spliced into the SQL as given (not
/// quoted); the table is quoted as an identifier path. A `count_only` query selects
/// the dialect's count projection and renders no `ORDER BY` or pagination. On SQL
/// Server an empty page (`limit <= 0`) renders `TOP (0)`, and a paginated query
/// with no sort gets `ORDER BY (SELECT 1)`.
pub fn render_select_query(dialect: DatabaseBackend, query: &SelectQuery) -> RenderedQuery {
    render_select_query_inner(dialect, query, false)
}

pub(super) fn render_write_decision_select_query(
    dialect: DatabaseBackend,
    query: &SelectQuery,
) -> RenderedQuery {
    render_select_query_inner(dialect, query, true)
}

/// Render `SELECT <function>(<column or *>) AS __gom_aggregate FROM <table>` with
/// the optional filter. The column is spliced as given and is not quoted. There is
/// no grouping, ordering or pagination.
pub fn render_aggregate_query(dialect: DatabaseBackend, query: &AggregateQuery) -> RenderedQuery {
    let argument = query.column.as_deref().unwrap_or("*");
    let projection = format!(
        "{}({}) AS __gom_aggregate",
        query.function.as_sql(),
        argument
    );
    let mut sql = format!(
        "SELECT {} FROM {}",
        projection,
        dialect.render_identifier_path(query.table)
    );
    let mut values = Vec::new();
    let mut next_index = 1usize;

    if let Some(filter) = &query.filter {
        let where_sql = render_filter_expression(dialect, filter, &mut next_index, &mut values);
        if !where_sql.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&where_sql);
        }
    }

    RenderedQuery { sql, values }
}

/// Render `DELETE FROM <table>` with the optional filter. Without a filter, or with
/// one that renders empty, the statement deletes every row of the table.
pub fn render_delete_query(dialect: DatabaseBackend, query: &DeleteQuery) -> RenderedQuery {
    let mut sql = format!(
        "DELETE FROM {}",
        dialect.render_identifier_path(query.table)
    );
    let mut values = Vec::new();
    let mut next_index = 1usize;

    if let Some(filter) = &query.filter {
        let where_sql = render_filter_expression(dialect, filter, &mut next_index, &mut values);
        if !where_sql.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&where_sql);
        }
    }

    RenderedQuery { sql, values }
}

/// Render an insert-or-update that resolves on `conflict_columns`.
/// `update_updated_at` also sets the `updated_at` column to the dialect's current
/// Unix time in seconds. Columns are quoted; `insert_values` are SQL fragments
/// (normally placeholders) spliced as given. PostgreSQL and SQLite render `ON
/// CONFLICT ... DO UPDATE`, SQL Server a multi-statement batch. With nothing to
/// update, the statement still resolves to the existing row. See
/// [`render_upsert_sql_with_managed_version`] for an entity with a managed version.
pub fn render_upsert_sql(
    dialect: DatabaseBackend,
    table: &str,
    insert_columns: &[&str],
    insert_values: &[&str],
    conflict_columns: &[&str],
    update_columns: &[&str],
    update_updated_at: bool,
) -> String {
    render_upsert_sql_with_managed_version(
        dialect,
        table,
        insert_columns,
        insert_values,
        conflict_columns,
        update_columns,
        update_updated_at,
        None,
    )
}

/// Render an upsert whose update branch also advances a managed version column.
///
/// The insert branch writes the declared default. The update branch sets
/// `version = version + 1` and only applies while the stored version is below
/// `i64::MAX`.
#[allow(clippy::too_many_arguments)]
pub fn render_upsert_sql_with_managed_version(
    dialect: DatabaseBackend,
    table: &str,
    insert_columns: &[&str],
    insert_values: &[&str],
    conflict_columns: &[&str],
    update_columns: &[&str],
    update_updated_at: bool,
    managed_version: Option<&str>,
) -> String {
    render_upsert_sql_with_clock(
        dialect,
        table,
        insert_columns,
        insert_values,
        conflict_columns,
        update_columns,
        update_updated_at.then(|| dialect.current_epoch_expr()),
        managed_version,
    )
}

/// Render a generated upsert with the entity's automatic update clock.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn render_upsert_sql_with_clock(
    dialect: DatabaseBackend,
    table: &str,
    insert_columns: &[&str],
    insert_values: &[&str],
    conflict_columns: &[&str],
    update_columns: &[&str],
    updated_at_expr: Option<&str>,
    managed_version: Option<&str>,
) -> String {
    render_upsert_sql_with_bound_keys(
        dialect,
        table,
        insert_columns,
        insert_values,
        conflict_columns,
        &[],
        update_columns,
        updated_at_expr,
        managed_version,
    )
}

/// The complete generated upsert statement with its placeholders numbered from
/// 1. It must not be normalized again: see `bound_columns` below.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_numbered_upsert_sql(
    dialect: DatabaseBackend,
    table: &str,
    insert_columns: &[&str],
    insert_values: &[&str],
    conflict_columns: &[&str],
    bound_columns: &[&str],
    update_columns: &[&str],
    updated_at_expr: Option<&str>,
    managed_version: Option<&str>,
) -> String {
    let mut next = 1usize;
    let numbered = insert_values
        .iter()
        .map(|value| {
            let sql = dialect.normalize_sql(value, next);
            next += super::super::dialect::placeholder_spans(dialect, value).len();
            sql
        })
        .collect::<Vec<_>>();
    render_upsert_sql_with_bound_keys(
        dialect,
        table,
        insert_columns,
        &numbered.iter().map(String::as_str).collect::<Vec<_>>(),
        conflict_columns,
        bound_columns,
        update_columns,
        updated_at_expr,
        managed_version,
    )
}

/// [`render_upsert_sql_with_clock`] where the SQL Server batch compares the
/// stored `bound_columns` of the conflict key with their insert values instead
/// of the copied source row. The copy has the database's default collation, and
/// SQL Server refuses to compare two columns of different collations; a bind
/// takes the collation of the stored column. The bind then occurs twice, so the
/// values of `bound_columns` need numbered placeholders.
#[allow(clippy::too_many_arguments)]
fn render_upsert_sql_with_bound_keys(
    dialect: DatabaseBackend,
    table: &str,
    insert_columns: &[&str],
    insert_values: &[&str],
    conflict_columns: &[&str],
    bound_columns: &[&str],
    update_columns: &[&str],
    updated_at_expr: Option<&str>,
    managed_version: Option<&str>,
) -> String {
    let quoted_table = dialect.render_table_identifier_path(table);
    let quoted_insert_columns = insert_columns
        .iter()
        .map(|column| dialect.quote_identifier_path(column))
        .collect::<Vec<_>>();
    let quoted_conflict_columns = conflict_columns
        .iter()
        .map(|column| dialect.quote_identifier_path(column))
        .collect::<Vec<_>>();
    if dialect == DatabaseBackend::Mssql {
        let mut assignments = update_columns
            .iter()
            .map(|column| {
                let quoted = dialect.quote_identifier_path(column);
                format!("target.{quoted} = source.{quoted}",)
            })
            .collect::<Vec<_>>();
        if let Some(clock) = updated_at_expr {
            assignments.push(format!(
                "target.{} = {}",
                dialect.quote_identifier("updated_at"),
                clock
            ));
        }
        let mut predicates = conflict_columns
            .iter()
            .map(|column| {
                let quoted = dialect.quote_identifier_path(column);
                let bound = bound_columns
                    .contains(column)
                    .then(|| {
                        quoted_insert_columns
                            .iter()
                            .position(|name| *name == quoted)
                    })
                    .flatten();
                match bound {
                    Some(index) => format!("target.{quoted} = {}", insert_values[index]),
                    None => format!("target.{quoted} = source.{quoted}"),
                }
            })
            .collect::<Vec<_>>();
        if let Some(column) = managed_version {
            let quoted = dialect.quote_identifier_path(column);
            assignments.push(format!("target.{quoted} = target.{quoted} + 1"));
            predicates.push(format!("target.{quoted} < {}", i64::MAX));
        }
        // With nothing to set, the update still has to find the existing row
        // (its row count decides whether the insert runs), so it assigns one
        // conflict column its own stored value.
        if assignments.is_empty()
            && let Some(column) = conflict_columns.first()
        {
            let quoted = dialect.quote_identifier_path(column);
            assignments.push(format!("target.{quoted} = target.{quoted}"));
        }
        let predicates = predicates.join(" AND ");
        let source_projection = insert_values
            .iter()
            .zip(&quoted_insert_columns)
            .map(|(value, column)| format!("{value} AS {column}"))
            .collect::<Vec<_>>()
            .join(", ");
        // The update's key-range lock must still be held when the insert
        // runs, so the pair shares one transaction: the caller's, or one the
        // batch opens and ends itself when it runs in autocommit. `TRY` stops
        // the batch at a failed update; without it (`XACT_ABORT` is off) the
        // failure would leave `@@ROWCOUNT` at 0 and the insert would run too.
        // The transaction count seen on entry travels in the source row, so
        // the batch declares no variable a surrounding batch could collide with.
        // `CATCH` must reach `THROW` with the original error whatever state it
        // finds. When the server already rolled back a caller's transaction
        // (a deadlock victim, a trigger), the source table created inside it
        // is gone and nothing is left to clean up; touching it would raise
        // error 208 in place of the real one. In an uncommittable transaction
        // (`XACT_STATE() = -1`) the table can be read but not dropped.
        let outer = "(SELECT TOP (1) [__graphql_orm_upsert_outer] FROM #graphql_orm_upsert_source)";
        return format!(
            "SELECT {source_projection}, @@TRANCOUNT AS [__graphql_orm_upsert_outer] \
             INTO #graphql_orm_upsert_source; \
             BEGIN TRY \
             IF {outer} = 0 BEGIN TRANSACTION; \
             UPDATE target WITH (UPDLOCK, HOLDLOCK) SET {} \
             FROM {quoted_table} AS target CROSS JOIN #graphql_orm_upsert_source AS source \
             WHERE {predicates}; \
             IF @@ROWCOUNT = 0 BEGIN \
             INSERT INTO {quoted_table} ({}) SELECT {} FROM #graphql_orm_upsert_source; END; \
             IF {outer} = 0 COMMIT TRANSACTION; \
             END TRY \
             BEGIN CATCH \
             IF OBJECT_ID(N'tempdb..#graphql_orm_upsert_source') IS NOT NULL BEGIN \
             IF {outer} = 0 AND @@TRANCOUNT > 0 ROLLBACK TRANSACTION; \
             IF XACT_STATE() <> -1 DROP TABLE #graphql_orm_upsert_source; \
             END; \
             THROW; \
             END CATCH; \
             DROP TABLE #graphql_orm_upsert_source",
            assignments.join(", "),
            quoted_insert_columns.join(", "),
            quoted_insert_columns.join(", "),
        );
    }
    let mut set_clauses = update_columns
        .iter()
        .map(|column| {
            let quoted = dialect.quote_identifier_path(column);
            format!("{quoted} = EXCLUDED.{quoted}")
        })
        .collect::<Vec<_>>();
    if let Some(clock) = updated_at_expr {
        set_clauses.push(format!(
            "{} = {}",
            dialect.quote_identifier("updated_at"),
            clock
        ));
    }
    let mut version_guard = String::new();
    if let Some(column) = managed_version {
        let quoted = dialect.quote_identifier_path(column);
        set_clauses.push(format!("{quoted} = {quoted_table}.{quoted} + 1"));
        version_guard = format!(" WHERE {quoted_table}.{quoted} < {}", i64::MAX);
    }
    // `DO UPDATE` needs an assignment. With nothing to set, keep one conflict
    // column at its stored value: the statement still resolves to the row.
    if set_clauses.is_empty()
        && let Some(column) = conflict_columns.first()
    {
        let quoted = dialect.quote_identifier_path(column);
        set_clauses.push(format!("{quoted} = {quoted_table}.{quoted}"));
    }

    format!(
        "INSERT INTO {} ({}) VALUES ({}) ON CONFLICT ({}) DO UPDATE SET {}{}",
        quoted_table,
        quoted_insert_columns.join(", "),
        insert_values.join(", "),
        quoted_conflict_columns.join(", "),
        set_clauses.join(", "),
        version_guard
    )
}

/// Render a bound insert that ignores one declared primary/unique conflict.
pub fn render_insert_if_absent_sql(
    dialect: DatabaseBackend,
    table: &str,
    insert_columns: &[&str],
    insert_values: &[&str],
    conflict_columns: &[&str],
) -> String {
    let table = dialect.render_table_identifier_path(table);
    let columns = insert_columns
        .iter()
        .map(|column| dialect.quote_identifier_path(column))
        .collect::<Vec<_>>()
        .join(", ");
    let conflicts = conflict_columns
        .iter()
        .map(|column| dialect.quote_identifier_path(column))
        .collect::<Vec<_>>()
        .join(", ");
    if dialect == DatabaseBackend::Mssql {
        let predicates = conflict_columns
            .iter()
            .map(|column| {
                let quoted = dialect.quote_identifier_path(column);
                format!("target.{quoted} = source.{quoted}")
            })
            .collect::<Vec<_>>()
            .join(" AND ");
        let source_projection = insert_values.join(", ");
        let source_columns = insert_columns
            .iter()
            .map(|column| format!("source.{}", dialect.quote_identifier_path(column)))
            .collect::<Vec<_>>()
            .join(", ");
        return format!(
            "INSERT INTO {table} ({columns}) SELECT {source_columns} \
             FROM (VALUES ({source_projection})) AS source ({columns}) \
             WHERE NOT EXISTS (SELECT 1 FROM {table} AS target WITH (UPDLOCK, HOLDLOCK) \
             WHERE {predicates})"
        );
    }
    format!(
        "INSERT INTO {table} ({columns}) VALUES ({}) ON CONFLICT ({conflicts}) DO NOTHING",
        insert_values.join(", ")
    )
}

/// Render a plain `INSERT INTO <table> (<columns>) VALUES (<values>)`. Columns are
/// quoted; `insert_values` are SQL fragments (normally placeholders) spliced as
/// given.
pub fn render_insert_sql(
    dialect: DatabaseBackend,
    table: &str,
    insert_columns: &[&str],
    insert_values: &[&str],
) -> String {
    let table = dialect.render_table_identifier_path(table);
    let columns = insert_columns
        .iter()
        .map(|column| dialect.quote_identifier_path(column))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "INSERT INTO {table} ({columns}) VALUES ({})",
        insert_values.join(", ")
    )
}

/// [`render_insert_sql`] for the backend this build was compiled for; see
/// [`current_backend`](super::super::current_backend) for the fallback when no
/// single backend is enabled.
pub fn build_insert_sql(table: &str, insert_columns: &[&str], insert_values: &[&str]) -> String {
    render_insert_sql(current_backend(), table, insert_columns, insert_values)
}

/// [`render_insert_if_absent_sql`] for the backend this build was compiled for; see
/// [`current_backend`](super::super::current_backend) for the fallback when no
/// single backend is enabled.
pub fn build_insert_if_absent_sql(
    table: &str,
    insert_columns: &[&str],
    insert_values: &[&str],
    conflict_columns: &[&str],
) -> String {
    render_insert_if_absent_sql(
        current_backend(),
        table,
        insert_columns,
        insert_values,
        conflict_columns,
    )
}

/// The bind placeholder for the 1-based parameter `index` on the backend this build
/// was compiled for.
pub fn backend_placeholder(index: usize) -> String {
    current_backend().placeholder(index)
}

/// Rebase the placeholders of the SQL fragment `sql` to start at `start_index`, for
/// the backend this build was compiled for. See
/// [`SqlDialect::normalize_sql`](super::super::SqlDialect::normalize_sql).
pub fn normalize_sql(sql: &str, start_index: usize) -> String {
    current_backend().normalize_sql(sql, start_index)
}

/// [`render_upsert_sql`] for the backend this build was compiled for; see
/// [`current_backend`](super::super::current_backend) for the fallback when no
/// single backend is enabled.
pub fn build_upsert_sql(
    table: &str,
    insert_columns: &[&str],
    insert_values: &[&str],
    conflict_columns: &[&str],
    update_columns: &[&str],
    update_updated_at: bool,
) -> String {
    build_upsert_sql_with_managed_version(
        table,
        insert_columns,
        insert_values,
        conflict_columns,
        update_columns,
        update_updated_at,
        None,
    )
}

/// [`build_upsert_sql`] for an entity with a managed version column.
pub fn build_upsert_sql_with_managed_version(
    table: &str,
    insert_columns: &[&str],
    insert_values: &[&str],
    conflict_columns: &[&str],
    update_columns: &[&str],
    update_updated_at: bool,
    managed_version: Option<&str>,
) -> String {
    render_upsert_sql_with_managed_version(
        current_backend(),
        table,
        insert_columns,
        insert_values,
        conflict_columns,
        update_columns,
        update_updated_at,
        managed_version,
    )
}
