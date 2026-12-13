use super::core::{
    AppliedMigrationRecord, DbAuthContext, MigrationApplicationMetadata, SchemaModel, SqlValue,
};
use super::dialect::{DatabaseBackend, SqlDialect};
use super::rls::{LiveRlsEnforcement, LiveRlsTable, LiveRlsTarget, RlsTableProbe};
use futures::future::BoxFuture;

/// Backend contract for fetching rows, decoding common values, and rendering SQL placeholders.
pub trait OrmBackend: Copy + Clone + Send + Sync + 'static {
    /// Driver pool or equivalent shared connection handle.
    type Pool: Clone + Send + Sync + 'static;
    /// Driver row returned by a read.
    type Row: Send + Sync + 'static;

    /// SQL dialect used by this backend.
    const DIALECT: DatabaseBackend;
    /// Whether this backend is read-only by default.
    const READ_ONLY: bool;

    /// Whether a bare pool was deliberately opened for entity writes when the
    /// backend's handles are read-only by default ([`Self::READ_ONLY`]).
    /// A generated helper given a pool instead of a `Database` uses it to
    /// build the default handle that pool stands for.
    #[doc(hidden)]
    fn pool_permits_entity_writes(_pool: &Self::Pool) -> bool {
        !Self::READ_ONLY
    }

    #[doc(hidden)]
    fn validate_keyset_order(
        _pool: &Self::Pool,
        _order: &[super::KeysetOrderColumn],
    ) -> Result<(), crate::graphql::errors::OrmPublicError> {
        Ok(())
    }

    /// Verify that the stored column in `row` compares equal to `bound` under
    /// this backend's keyset ordering and predicate rules.
    #[doc(hidden)]
    fn validate_keyset_row_value(
        _row: &Self::Row,
        _column: &str,
        _bound: Option<&SqlValue>,
    ) -> crate::Result<()> {
        Ok(())
    }

    /// Execute a bound statement and return all rows.
    ///
    /// # Errors
    ///
    /// Propagates errors from preparing or executing the statement.
    fn fetch_rows<'a>(
        pool: &'a Self::Pool,
        sql: &'a str,
        values: &'a [SqlValue],
    ) -> BoxFuture<'a, crate::Result<Vec<Self::Row>>>;

    /// Fetch rows with optional database authorization context. The default delegates to `fetch_rows`.
    ///
    /// # Errors
    ///
    /// Propagates read errors and any failure to establish the backend's authorization context.
    fn fetch_rows_with_auth<'a>(
        pool: &'a Self::Pool,
        sql: &'a str,
        values: &'a [SqlValue],
        _auth: Option<&'a DbAuthContext>,
    ) -> BoxFuture<'a, crate::Result<Vec<Self::Row>>> {
        Self::fetch_rows(pool, sql, values)
    }

    #[expect(
        clippy::type_complexity,
        reason = "maintain the public backend trait signature for paired reads"
    )]
    /// Fetch results for two statements using optional database authorization context.
    ///
    /// # Errors
    ///
    /// Propagates failures from either read or from establishing the backend's authorization context.
    fn fetch_rows_pair_with_auth<'a>(
        pool: &'a Self::Pool,
        first_sql: &'a str,
        first_values: &'a [SqlValue],
        second_sql: &'a str,
        second_values: &'a [SqlValue],
        _auth: Option<&'a DbAuthContext>,
    ) -> BoxFuture<'a, crate::Result<(Vec<Self::Row>, Vec<Self::Row>)>> {
        Box::pin(async move {
            let first = Self::fetch_rows(pool, first_sql, first_values).await?;
            let second = Self::fetch_rows(pool, second_sql, second_values).await?;
            Ok((first, second))
        })
    }

    /// Run an admitted read in one transaction carrying `auth`.
    ///
    /// Runs `prelude` (for example locks), then `admission`; when `admission`
    /// returns any row the transaction is rolled back and the reads never run
    /// (`Ok(None)`). Otherwise each of `reads` runs in order and the transaction
    /// commits. An `Err` means the prelude or admission failed; a read failure
    /// is `Ok(Some(Err(..)))`. Backends without transactional reads run the
    /// statements one after another.
    #[allow(clippy::type_complexity)]
    fn fetch_rows_admitted_with_auth<'a>(
        pool: &'a Self::Pool,
        prelude: &'a [&'a str],
        admission: (&'a str, &'a [SqlValue]),
        reads: &'a [(&'a str, &'a [SqlValue])],
        _auth: Option<&'a DbAuthContext>,
    ) -> BoxFuture<'a, crate::Result<Option<crate::Result<Vec<Vec<Self::Row>>>>>> {
        Box::pin(async move {
            for sql in prelude {
                Self::fetch_rows(pool, sql, &[]).await?;
            }
            if !Self::fetch_rows(pool, admission.0, admission.1)
                .await?
                .is_empty()
            {
                return Ok(None);
            }
            let mut results = Vec::with_capacity(reads.len());
            for (sql, values) in reads {
                match Self::fetch_rows(pool, sql, values).await {
                    Ok(rows) => results.push(rows),
                    Err(error) => return Ok(Some(Err(error))),
                }
            }
            Ok(Some(Ok(results)))
        })
    }

    /// Decode a named column as a signed 64-bit integer.
    ///
    /// # Errors
    ///
    /// Returns a driver error if the column is missing or cannot be decoded.
    fn try_get_i64(row: &Self::Row, column: &str) -> crate::Result<i64>;
    /// Decode a named column as a 64-bit floating-point number.
    ///
    /// # Errors
    ///
    /// Returns a driver error if the column is missing or cannot be decoded.
    fn try_get_f64(row: &Self::Row, column: &str) -> crate::Result<f64>;
    /// Decode a named column as a string.
    ///
    /// # Errors
    ///
    /// Returns a driver error if the column is missing or cannot be decoded.
    fn try_get_string(row: &Self::Row, column: &str) -> crate::Result<String>;
    /// Decode a named column as a signed 64-bit integer and return `None` for SQL `NULL`.
    ///
    /// # Errors
    ///
    /// Returns a driver error if the column is missing or cannot be decoded.
    fn try_get_optional_i64(row: &Self::Row, column: &str) -> crate::Result<Option<i64>>;
    /// Decode a named column as a 64-bit floating-point number and return `None` for SQL `NULL`.
    ///
    /// # Errors
    ///
    /// Returns a driver error if the column is missing or cannot be decoded.
    fn try_get_optional_f64(row: &Self::Row, column: &str) -> crate::Result<Option<f64>>;
    /// Decode a named column as a string and return `None` for SQL `NULL`.
    ///
    /// # Errors
    ///
    /// Returns a driver error if the column is missing or cannot be decoded.
    fn try_get_optional_string(row: &Self::Row, column: &str) -> crate::Result<Option<String>>;
    /// Decode a named binary column and return `None` for SQL `NULL`.
    ///
    /// Out-of-tree backends default to an unsupported error to preserve source
    /// compatibility.
    ///
    /// # Errors
    ///
    /// Returns a driver error if the column is missing, unsupported, or cannot
    /// be decoded as bytes.
    fn try_get_optional_bytes(_row: &Self::Row, _column: &str) -> crate::Result<Option<Vec<u8>>> {
        Err(sqlx::Error::Protocol(
            "try_get_optional_bytes unsupported by backend".into(),
        ))
    }

    /// Render the dialect's placeholder for a one-based bind index.
    fn placeholder(index: usize) -> String {
        Self::DIALECT.placeholder(index)
    }

    /// Normalize a complete statement at the driver binding boundary.
    ///
    /// PostgreSQL statements using only native `$n` parameters preserve their
    /// indices and repeated identity; rebasing adds `start_index - 1` to each
    /// index. Anonymous or mixed placeholder forms retain legacy occurrence
    /// rebasing. [`SqlDialect::normalize_sql`] separately rebases static query
    /// fragments by occurrence, before their ordered values are composed.
    fn normalize_sql(sql: &str, start_index: usize) -> String {
        if Self::DIALECT == DatabaseBackend::Postgres {
            super::dialect::normalize_postgres_statement(sql, start_index)
        } else {
            Self::DIALECT.normalize_sql(sql, start_index)
        }
    }
}

/// Backend operations that use SQLx pools, executors, or transactions.
pub trait SqlxBackend: OrmBackend {
    /// SQLx database driver type.
    type Database: sqlx::Database;
    /// Driver result from executing a statement without fetching rows.
    type QueryResult;

    /// Exact affected-row count for a backend query result.
    ///
    /// The default fails closed for out-of-tree backends: any nonempty purge
    /// selection will fail its cardinality check unless the backend opts in.
    #[doc(hidden)]
    fn rows_affected(_result: &Self::QueryResult) -> u64 {
        0
    }

    /// Execute a bound statement on the supplied SQLx executor and collect its rows.
    ///
    /// # Errors
    ///
    /// Propagates errors from binding or executing the statement.
    fn fetch_rows_on<'e, E>(
        executor: E,
        sql: String,
        values: Vec<SqlValue>,
    ) -> BoxFuture<'e, crate::Result<Vec<Self::Row>>>
    where
        E: sqlx::Executor<'e, Database = Self::Database> + Send + 'e;

    /// Execute a bound statement through the pool and return the SQLx query result.
    ///
    /// # Errors
    ///
    /// Propagates errors from binding or executing the statement.
    fn execute_with_binds<'a>(
        pool: &'a Self::Pool,
        sql: &'a str,
        values: &'a [SqlValue],
    ) -> BoxFuture<'a, crate::Result<Self::QueryResult>>;

    /// Execute a bound statement on the supplied SQLx executor and return its query result.
    ///
    /// # Errors
    ///
    /// Propagates errors from binding or executing the statement.
    fn execute_with_binds_on<'e, E>(
        executor: E,
        sql: String,
        values: Vec<SqlValue>,
    ) -> BoxFuture<'e, crate::Result<Self::QueryResult>>
    where
        E: sqlx::Executor<'e, Database = Self::Database> + Send + 'e;

    /// Apply authorization context to an open SQLx transaction. The default is a no-op.
    ///
    /// # Errors
    ///
    /// Propagates any failure to establish the backend's transaction-local context.
    fn apply_auth_context_to_transaction<'a>(
        _tx: &'a mut sqlx::Transaction<'_, Self::Database>,
        _auth: Option<&'a DbAuthContext>,
    ) -> BoxFuture<'a, crate::Result<()>> {
        Box::pin(async { Ok(()) })
    }
}

/// Driver-neutral capability for executing entity data mutations.
///
/// Implementations own their transaction handle and never expose a driver
/// connection through generated repository APIs. [`SqlxBackend`] remains the
/// SQLx-specific read/execution adapter used by SQLite and PostgreSQL, while
/// this trait also permits non-SQLx drivers such as Tiberius.
pub trait WriteBackend: OrmBackend {
    /// Backend-specific result from a statement that does not return rows.
    type WriteResult: Send + 'static;

    /// One connection-pinned transaction owned by this backend.
    type Transaction<'pool>: Send + 'pool
    where
        Self: 'pool;

    /// Exact affected-row count for a completed write result.
    fn rows_affected(result: &Self::WriteResult) -> u64;

    /// Execute a bound statement directly on the pool.
    fn execute_with_binds<'a>(
        pool: &'a Self::Pool,
        sql: &'a str,
        values: &'a [SqlValue],
    ) -> BoxFuture<'a, crate::Result<Self::WriteResult>>;

    /// Begin a connection-pinned ORM transaction.
    fn begin_write_transaction<'a>(
        pool: &'a Self::Pool,
        mode: super::core::TransactionMode,
    ) -> BoxFuture<'a, crate::Result<Self::Transaction<'a>>>;

    /// Begin a transaction that can finish on a task independent of its caller.
    /// Backends without owned transactions fall back to `begin_write_transaction`.
    #[doc(hidden)]
    fn begin_owned_write_transaction(
        _pool: &Self::Pool,
        _mode: super::core::TransactionMode,
    ) -> Option<BoxFuture<'_, crate::Result<Self::Transaction<'static>>>> {
        None
    }

    /// Fetch rows through the pinned transaction.
    fn fetch_rows_in_transaction<'a>(
        transaction: &'a mut Self::Transaction<'_>,
        sql: &'a str,
        values: &'a [SqlValue],
    ) -> BoxFuture<'a, crate::Result<Vec<Self::Row>>>;

    /// Execute a bound statement through the pinned transaction.
    fn execute_in_transaction<'a>(
        transaction: &'a mut Self::Transaction<'_>,
        sql: &'a str,
        values: &'a [SqlValue],
    ) -> BoxFuture<'a, crate::Result<Self::WriteResult>>;

    /// Apply transaction-local database authorization state.
    fn apply_auth_context_to_write_transaction<'a>(
        _transaction: &'a mut Self::Transaction<'_>,
        _auth: Option<&'a DbAuthContext>,
    ) -> BoxFuture<'a, crate::Result<()>> {
        Box::pin(async { Ok(()) })
    }

    /// Commit and consume the transaction.
    fn commit_write_transaction<'a>(
        transaction: Self::Transaction<'a>,
    ) -> BoxFuture<'a, crate::Result<()>>
    where
        Self: 'a;

    /// Roll back and consume the transaction.
    fn rollback_write_transaction<'a>(
        transaction: Self::Transaction<'a>,
    ) -> BoxFuture<'a, crate::Result<()>>
    where
        Self: 'a;

    /// Classify a safe public backend error as transaction-retryable.
    fn is_retryable_write_error(error: &sqlx::Error) -> bool;
}

/// Backend capability used by the public ORM-managed transaction runner.
pub trait TransactionBackend: WriteBackend {
    /// Begin a read-only snapshot on one connection.
    #[doc(hidden)]
    fn begin_read_snapshot(
        _pool: &Self::Pool,
    ) -> BoxFuture<'_, Result<Self::Transaction<'_>, super::ReadSnapshotError>> {
        Box::pin(async { Err(super::ReadSnapshotError::UnsupportedBackend) })
    }

    /// Establish the narrowly scoped append-only retention bypass for one
    /// generated entity in the current transaction.
    #[doc(hidden)]
    fn set_retention_context<'a>(
        _tx: &'a mut Self::Transaction<'_>,
        _table_name: &'a str,
    ) -> BoxFuture<'a, crate::Result<()>> {
        Box::pin(async {
            Err(sqlx::Error::Protocol(
                "retention maintenance is not supported by this backend".to_string(),
            ))
        })
    }

    /// Clear every retention marker before commit. Rollback/drop also clears
    /// backend-local state, but explicit clearing prevents pooled reuse after
    /// a successful commit from inheriting capability.
    #[doc(hidden)]
    fn clear_retention_context<'a>(
        _tx: &'a mut Self::Transaction<'_>,
    ) -> BoxFuture<'a, crate::Result<()>> {
        Box::pin(async {
            Err(sqlx::Error::Protocol(
                "retention maintenance is not supported by this backend".to_string(),
            ))
        })
    }
}
#[allow(async_fn_in_trait)]
/// Backend capability for read-only live schema inspection.
///
/// Backends that implement this trait can power validation against an existing
/// database without applying schema changes.
pub trait IntrospectionBackend: OrmBackend {
    /// Return a structured schema model for the live database.
    async fn introspect_schema(pool: &Self::Pool) -> crate::Result<SchemaModel>;

    /// Return the live schema as [`introspect_schema`](Self::introspect_schema)
    /// does, and also every table in `declared_tables` that the backend's
    /// default read does not cover.
    ///
    /// PostgreSQL reads the tables of the session's current schema. A table
    /// an entity declares with a schema (`table = "audit.logs"`) lives
    /// elsewhere, so planning and validation pass the target's table paths
    /// here and each existing schema-qualified table is reported under its
    /// declared path. Tables of other schemas that no path names are never
    /// reported. The default implementation ignores `declared_tables`.
    async fn introspect_schema_including(
        pool: &Self::Pool,
        declared_tables: &[&str],
    ) -> crate::Result<SchemaModel> {
        let _ = declared_tables;
        Self::introspect_schema(pool).await
    }
}

#[allow(async_fn_in_trait)]
/// Backend capability for introspecting PostgreSQL RLS state.
///
/// Non-Postgres backends use the default empty implementation so full schema
/// target validation can remain backend-generic.
pub trait RlsIntrospectionBackend: OrmBackend {
    /// Probe whether row security filters each supplied SQL identifier path for
    /// the current role. Results preserve input order, including duplicates.
    /// `None` means unresolved or unsupported, never proof of unfiltered reads.
    /// Callers must treat errors and incomplete results as unknown.
    /// Inactive security does not prove a relation exists or that an ORM row
    /// policy permits reads; SQLite reports inactivity without a lookup.
    ///
    /// # Errors
    /// Returns an error if the backend cannot complete the catalog probe.
    async fn probe_row_security(
        _pool: &Self::Pool,
        paths: &[String],
    ) -> crate::Result<Vec<Option<bool>>> {
        Ok(vec![None; paths.len()])
    }

    /// Return live table RLS flags and policies known to this backend.
    ///
    /// Tables are keyed by a flattened `schema_table` name (bare for
    /// `public`), so `audit.logs` and `public.audit_logs` share a key, and
    /// `FOR ALL` policies are omitted. Target validation does not use it: it
    /// reads each table by the path the plan's SQL resolves, through
    /// [`introspect_rls_target`](Self::introspect_rls_target) and
    /// [`introspect_rls_enforcement`](Self::introspect_rls_enforcement).
    #[deprecated(
        since = "0.132.0",
        note = "keys tables by flattened name and omits FOR ALL policies; use introspect_rls_target and introspect_rls_enforcement"
    )]
    async fn introspect_rls(_pool: &Self::Pool) -> crate::Result<Vec<LiveRlsTable>> {
        Ok(Vec::new())
    }

    /// Return the live RLS state of each probed table and the RLS helper
    /// functions, with PostgreSQL's rendering of the declared and live
    /// policy expressions.
    ///
    /// Each probe's path is resolved as the plan's SQL resolves it. The
    /// expressions are rendered by parsing each one against that table in a
    /// temporary view with `search_path` pinned to `pg_catalog, pg_temp`,
    /// inside a transaction that is rolled back, so the
    /// declared and the live expressions are compared in the same form.
    async fn introspect_rls_target(
        _pool: &Self::Pool,
        _probes: &[RlsTableProbe],
    ) -> crate::Result<LiveRlsTarget> {
        Ok(LiveRlsTarget::default())
    }

    /// Return whether the current connection role is subject to RLS.
    ///
    /// `None` means the backend has no row security to enforce.
    async fn introspect_rls_enforcement(
        _pool: &Self::Pool,
    ) -> crate::Result<Option<LiveRlsEnforcement>> {
        Ok(None)
    }
}

#[allow(async_fn_in_trait)]
/// Backend capability for applying explicit schema migrations.
///
/// SQLite and Postgres implement this trait. MSSQL intentionally does not,
/// which keeps migration application unavailable even when entity DML is
/// deliberately enabled for an externally managed SQL Server schema.
pub trait MigrationBackend: IntrospectionBackend + WriteBackend {
    /// Validate backend-specific migration directives without mutating the
    /// database, before preparing migration infrastructure. Apply must repeat
    /// this validation inside its transaction to guard against schema races.
    async fn preflight_migration_statements<S>(
        _pool: &Self::Pool,
        _statements: &[S],
    ) -> crate::Result<()>
    where
        S: AsRef<str> + Send + Sync,
    {
        Ok(())
    }

    /// Prepare backend-owned migration infrastructure such as history tables.
    async fn prepare_migration_runtime(pool: &Self::Pool) -> crate::Result<()>;

    /// Load applied migration records from the backend's history table.
    async fn load_applied_migrations(
        pool: &Self::Pool,
    ) -> crate::Result<Vec<AppliedMigrationRecord>>;

    /// Apply rendered SQL statements transactionally and optionally record history.
    async fn apply_migration_statements_transactionally<S>(
        pool: &Self::Pool,
        version: &str,
        description: &str,
        statements: &[S],
        metadata: Option<&MigrationApplicationMetadata>,
        record_history: bool,
    ) -> crate::Result<()>
    where
        S: AsRef<str> + Send + Sync;
}
/// Marker for write backends that support generated subscriptions.
pub trait SubscriptionBackend: WriteBackend {}

#[derive(Copy, Clone, Debug)]
/// Backend marker for SQLite.
pub struct SqliteBackend;

#[derive(Copy, Clone, Debug)]
/// Backend marker for PostgreSQL.
pub struct PostgresBackend;

#[derive(Copy, Clone, Debug)]
/// Backend marker for SQL Server.
pub struct MssqlBackend;

#[derive(Copy, Clone, Debug)]
/// Placeholder backend used when no single read backend is selected.
pub struct NoDefaultBackend;

#[cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]
/// Default backend when only SQLite is enabled.
pub type DefaultBackend = SqliteBackend;

#[cfg(all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql"))))]
/// Default backend when only PostgreSQL is enabled.
pub type DefaultBackend = PostgresBackend;

#[cfg(all(feature = "_mssql", not(any(feature = "sqlite", feature = "postgres"))))]
/// Default backend when only SQL Server is enabled.
pub type DefaultBackend = MssqlBackend;

#[cfg(not(any(
    all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))),
    all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql"))),
    all(feature = "_mssql", not(any(feature = "sqlite", feature = "postgres")))
)))]
/// Placeholder default when an explicit backend is required.
pub type DefaultBackend = NoDefaultBackend;

#[cfg(feature = "sqlite")]
/// Compatibility write backend when SQLite is enabled.
pub type DefaultWriteBackend = SqliteBackend;

#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
/// Compatibility write backend when PostgreSQL is enabled without SQLite.
pub type DefaultWriteBackend = PostgresBackend;

#[cfg(all(feature = "_mssql", not(any(feature = "sqlite", feature = "postgres"))))]
/// Compatibility write backend in SQL Server-only builds.
pub type DefaultWriteBackend = MssqlBackend;

#[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "_mssql")))]
/// Placeholder write backend when no database backend is enabled.
pub type DefaultWriteBackend = NoDefaultBackend;

impl OrmBackend for NoDefaultBackend {
    type Pool = ();
    type Row = ();

    const DIALECT: DatabaseBackend = DatabaseBackend::Sqlite;
    const READ_ONLY: bool = true;

    fn fetch_rows<'a>(
        _pool: &'a Self::Pool,
        _sql: &'a str,
        _values: &'a [SqlValue],
    ) -> BoxFuture<'a, crate::Result<Vec<Self::Row>>> {
        Box::pin(async {
            Err(sqlx::Error::Protocol(
                "graphql-orm backend is ambiguous; specify an entity/root backend".to_string(),
            ))
        })
    }

    fn try_get_i64(_row: &Self::Row, column: &str) -> crate::Result<i64> {
        Err(sqlx::Error::ColumnNotFound(column.to_string()))
    }

    fn try_get_f64(_row: &Self::Row, column: &str) -> crate::Result<f64> {
        Err(sqlx::Error::ColumnNotFound(column.to_string()))
    }

    fn try_get_string(_row: &Self::Row, column: &str) -> crate::Result<String> {
        Err(sqlx::Error::ColumnNotFound(column.to_string()))
    }

    fn try_get_optional_i64(_row: &Self::Row, column: &str) -> crate::Result<Option<i64>> {
        Err(sqlx::Error::ColumnNotFound(column.to_string()))
    }

    fn try_get_optional_f64(_row: &Self::Row, column: &str) -> crate::Result<Option<f64>> {
        Err(sqlx::Error::ColumnNotFound(column.to_string()))
    }

    fn try_get_optional_string(_row: &Self::Row, column: &str) -> crate::Result<Option<String>> {
        Err(sqlx::Error::ColumnNotFound(column.to_string()))
    }
}

#[cfg(feature = "sqlite")]
impl OrmBackend for SqliteBackend {
    type Pool = sqlx::SqlitePool;
    type Row = sqlx::sqlite::SqliteRow;

    const DIALECT: DatabaseBackend = DatabaseBackend::Sqlite;
    const READ_ONLY: bool = false;

    fn fetch_rows<'a>(
        pool: &'a Self::Pool,
        sql: &'a str,
        values: &'a [SqlValue],
    ) -> BoxFuture<'a, crate::Result<Vec<Self::Row>>> {
        Box::pin(async move {
            let mut query = sqlx::query(sql);
            for value in values {
                query = bind_sqlite_value(query, value);
            }
            query.fetch_all(pool).await
        })
    }

    fn try_get_i64(row: &Self::Row, column: &str) -> crate::Result<i64> {
        sqlite_try_get_required(row, column)
    }

    fn try_get_f64(row: &Self::Row, column: &str) -> crate::Result<f64> {
        sqlite_try_get_required(row, column)
    }

    fn try_get_string(row: &Self::Row, column: &str) -> crate::Result<String> {
        sqlite_try_get_required(row, column)
    }

    fn validate_keyset_row_value(
        row: &Self::Row,
        column: &str,
        bound: Option<&SqlValue>,
    ) -> crate::Result<()> {
        sqlite_validate_keyset_row_value(row, column, bound)
    }

    fn try_get_optional_i64(row: &Self::Row, column: &str) -> crate::Result<Option<i64>> {
        use sqlx::Row;
        row.try_get(column)
    }

    fn try_get_optional_f64(row: &Self::Row, column: &str) -> crate::Result<Option<f64>> {
        use sqlx::Row;
        row.try_get(column)
    }

    fn try_get_optional_string(row: &Self::Row, column: &str) -> crate::Result<Option<String>> {
        use sqlx::Row;
        row.try_get(column)
    }

    fn try_get_optional_bytes(row: &Self::Row, column: &str) -> crate::Result<Option<Vec<u8>>> {
        use sqlx::Row;
        row.try_get(column)
    }
}

#[cfg(feature = "sqlite")]
impl SqlxBackend for SqliteBackend {
    type Database = sqlx::Sqlite;
    type QueryResult = sqlx::sqlite::SqliteQueryResult;

    fn rows_affected(result: &Self::QueryResult) -> u64 {
        result.rows_affected()
    }

    fn fetch_rows_on<'e, E>(
        executor: E,
        sql: String,
        values: Vec<SqlValue>,
    ) -> BoxFuture<'e, crate::Result<Vec<Self::Row>>>
    where
        E: sqlx::Executor<'e, Database = Self::Database> + Send + 'e,
    {
        Box::pin(async move {
            let mut query = sqlx::query(&sql);
            for value in &values {
                query = bind_sqlite_value(query, value);
            }
            query.fetch_all(executor).await
        })
    }

    fn execute_with_binds<'a>(
        pool: &'a Self::Pool,
        sql: &'a str,
        values: &'a [SqlValue],
    ) -> BoxFuture<'a, crate::Result<Self::QueryResult>> {
        Box::pin(async move {
            super::ensure_sql_write_allowed()?;
            let mut query = sqlx::query(sql);
            for value in values {
                query = bind_sqlite_value(query, value);
            }
            query.execute(pool).await
        })
    }

    fn execute_with_binds_on<'e, E>(
        executor: E,
        sql: String,
        values: Vec<SqlValue>,
    ) -> BoxFuture<'e, crate::Result<Self::QueryResult>>
    where
        E: sqlx::Executor<'e, Database = Self::Database> + Send + 'e,
    {
        Box::pin(async move {
            super::ensure_sql_write_allowed()?;
            let mut query = sqlx::query(&sql);
            for value in &values {
                query = bind_sqlite_value(query, value);
            }
            query.execute(executor).await
        })
    }
}

#[cfg(feature = "sqlite")]
impl WriteBackend for SqliteBackend {
    type WriteResult = sqlx::sqlite::SqliteQueryResult;
    type Transaction<'pool> = sqlx::Transaction<'pool, sqlx::Sqlite>;

    fn rows_affected(result: &Self::WriteResult) -> u64 {
        result.rows_affected()
    }

    fn execute_with_binds<'a>(
        pool: &'a Self::Pool,
        sql: &'a str,
        values: &'a [SqlValue],
    ) -> BoxFuture<'a, crate::Result<Self::WriteResult>> {
        <Self as SqlxBackend>::execute_with_binds(pool, sql, values)
    }

    fn begin_write_transaction<'a>(
        pool: &'a Self::Pool,
        mode: super::core::TransactionMode,
    ) -> BoxFuture<'a, crate::Result<Self::Transaction<'a>>> {
        Box::pin(async move {
            Self::begin_owned_write_transaction(pool, mode)
                .expect("this backend supports owned write transactions")
                .await
        })
    }

    fn begin_owned_write_transaction(
        pool: &Self::Pool,
        mode: super::core::TransactionMode,
    ) -> Option<BoxFuture<'_, crate::Result<Self::Transaction<'static>>>> {
        Some(Box::pin(async move {
            mode.require_write()?;
            super::ensure_sql_write_allowed()?;
            match mode {
                super::core::TransactionMode::Default => pool.begin().await,
                super::core::TransactionMode::StateMachine => {
                    pool.begin_with("BEGIN IMMEDIATE").await
                }
                super::core::TransactionMode::ReadSnapshot => unreachable!("write mode checked"),
            }
        }))
    }

    fn fetch_rows_in_transaction<'a>(
        transaction: &'a mut Self::Transaction<'_>,
        sql: &'a str,
        values: &'a [SqlValue],
    ) -> BoxFuture<'a, crate::Result<Vec<Self::Row>>> {
        let sql = sql.to_string();
        let values = values.to_vec();
        <Self as SqlxBackend>::fetch_rows_on(transaction.as_mut(), sql, values)
    }

    fn execute_in_transaction<'a>(
        transaction: &'a mut Self::Transaction<'_>,
        sql: &'a str,
        values: &'a [SqlValue],
    ) -> BoxFuture<'a, crate::Result<Self::WriteResult>> {
        let sql = sql.to_string();
        let values = values.to_vec();
        <Self as SqlxBackend>::execute_with_binds_on(transaction.as_mut(), sql, values)
    }

    fn commit_write_transaction<'a>(
        transaction: Self::Transaction<'a>,
    ) -> BoxFuture<'a, crate::Result<()>> {
        Box::pin(async move { transaction.commit().await })
    }

    fn rollback_write_transaction<'a>(
        transaction: Self::Transaction<'a>,
    ) -> BoxFuture<'a, crate::Result<()>> {
        Box::pin(async move { transaction.rollback().await })
    }

    fn is_retryable_write_error(error: &sqlx::Error) -> bool {
        error
            .as_database_error()
            .and_then(|error| error.code())
            .is_some_and(|code| matches!(code.as_ref(), "5" | "6" | "261" | "262" | "517"))
    }
}
#[cfg(feature = "sqlite")]
impl TransactionBackend for SqliteBackend {
    fn begin_read_snapshot(
        pool: &Self::Pool,
    ) -> BoxFuture<'_, Result<Self::Transaction<'_>, super::ReadSnapshotError>> {
        Box::pin(async move {
            let classify = crate::db::classify_read_snapshot_error::<Self>;
            let mut tx = pool.begin().await.map_err(classify)?;
            require_sqlite_snapshot_schema(tx.as_mut(), "main").await?;
            let databases: Vec<(i32, String, String)> = sqlx::query_as("PRAGMA database_list")
                .fetch_all(tx.as_mut())
                .await
                .map_err(classify)?;
            for (_, schema, file) in databases {
                if schema != "main" && schema != "temp" && !file.is_empty() {
                    require_sqlite_snapshot_schema(tx.as_mut(), &schema).await?;
                }
            }
            Ok(tx)
        })
    }

    fn set_retention_context<'a>(
        tx: &'a mut Self::Transaction<'_>,
        table_name: &'a str,
    ) -> BoxFuture<'a, crate::Result<()>> {
        Box::pin(async move {
            sqlx::query("DELETE FROM __graphql_orm_retention_context")
                .execute(tx.as_mut())
                .await?;
            sqlx::query(
                "INSERT INTO __graphql_orm_retention_context (table_name) VALUES (?) \
                 ON CONFLICT(table_name) DO NOTHING",
            )
            .bind(table_name)
            .execute(tx.as_mut())
            .await?;
            Ok(())
        })
    }

    fn clear_retention_context<'a>(
        tx: &'a mut Self::Transaction<'_>,
    ) -> BoxFuture<'a, crate::Result<()>> {
        Box::pin(async move {
            sqlx::query("DELETE FROM __graphql_orm_retention_context")
                .execute(tx.as_mut())
                .await?;
            Ok(())
        })
    }
}
#[cfg(feature = "sqlite")]
#[allow(
    clippy::result_large_err,
    reason = "SQLite snapshot validation returns the public snapshot error for both PRAGMA failures and unsupported settings"
)]
async fn require_sqlite_snapshot_schema(
    connection: &mut sqlx::SqliteConnection,
    schema: &str,
) -> Result<(), super::ReadSnapshotError> {
    use super::ReadSnapshotError;

    let classify = crate::db::classify_read_snapshot_error::<SqliteBackend>;
    // SQLite returns raw schema names. Quote the entire name as one identifier.
    let schema = DatabaseBackend::Sqlite.delimit_raw_identifier(schema);
    let journal: String = sqlx::query_scalar(&format!("PRAGMA {schema}.journal_mode"))
        .fetch_one(&mut *connection)
        .await
        .map_err(classify)?;
    if !journal.eq_ignore_ascii_case("wal") {
        return Err(ReadSnapshotError::SqliteWalRequired);
    }
    let locking: String = sqlx::query_scalar(&format!("PRAGMA {schema}.locking_mode"))
        .fetch_one(connection)
        .await
        .map_err(classify)?;
    if !locking.eq_ignore_ascii_case("normal") {
        return Err(ReadSnapshotError::SqliteNormalLockingRequired);
    }
    Ok(())
}

#[cfg(feature = "sqlite")]
impl SubscriptionBackend for SqliteBackend {}

#[cfg(feature = "postgres")]
impl OrmBackend for PostgresBackend {
    type Pool = sqlx::PgPool;
    type Row = sqlx::postgres::PgRow;

    const DIALECT: DatabaseBackend = DatabaseBackend::Postgres;
    const READ_ONLY: bool = false;

    fn fetch_rows<'a>(
        pool: &'a Self::Pool,
        sql: &'a str,
        values: &'a [SqlValue],
    ) -> BoxFuture<'a, crate::Result<Vec<Self::Row>>> {
        Box::pin(async move {
            let sql = Self::normalize_sql(sql, 1);
            let mut query = sqlx::query(&sql);
            for value in values {
                query = bind_postgres_value(query, value);
            }
            query.fetch_all(pool).await
        })
    }

    fn fetch_rows_with_auth<'a>(
        pool: &'a Self::Pool,
        sql: &'a str,
        values: &'a [SqlValue],
        auth: Option<&'a DbAuthContext>,
    ) -> BoxFuture<'a, crate::Result<Vec<Self::Row>>> {
        Box::pin(async move {
            let Some(auth) = auth else {
                return Self::fetch_rows(pool, sql, values).await;
            };

            let mut tx = pool.begin().await?;
            apply_postgres_auth_context(&mut tx, auth).await?;
            let sql = Self::normalize_sql(sql, 1);
            let mut query = sqlx::query(&sql);
            for value in values {
                query = bind_postgres_value(query, value);
            }
            let rows = query.fetch_all(&mut *tx).await?;
            tx.commit().await?;
            Ok(rows)
        })
    }

    fn fetch_rows_pair_with_auth<'a>(
        pool: &'a Self::Pool,
        first_sql: &'a str,
        first_values: &'a [SqlValue],
        second_sql: &'a str,
        second_values: &'a [SqlValue],
        auth: Option<&'a DbAuthContext>,
    ) -> BoxFuture<'a, crate::Result<(Vec<Self::Row>, Vec<Self::Row>)>> {
        Box::pin(async move {
            let mut tx = pool.begin().await?;
            if let Some(auth) = auth {
                apply_postgres_auth_context(&mut tx, auth).await?;
            }

            let first_sql = Self::normalize_sql(first_sql, 1);
            let mut first_query = sqlx::query(&first_sql);
            for value in first_values {
                first_query = bind_postgres_value(first_query, value);
            }
            let first = first_query.fetch_all(&mut *tx).await?;

            let second_sql = Self::normalize_sql(second_sql, 1);
            let mut second_query = sqlx::query(&second_sql);
            for value in second_values {
                second_query = bind_postgres_value(second_query, value);
            }
            let second = second_query.fetch_all(&mut *tx).await?;

            tx.commit().await?;
            Ok((first, second))
        })
    }

    fn fetch_rows_admitted_with_auth<'a>(
        pool: &'a Self::Pool,
        prelude: &'a [&'a str],
        admission: (&'a str, &'a [SqlValue]),
        reads: &'a [(&'a str, &'a [SqlValue])],
        auth: Option<&'a DbAuthContext>,
    ) -> BoxFuture<'a, crate::Result<Option<crate::Result<Vec<Vec<Self::Row>>>>>> {
        Box::pin(async move {
            let mut tx = pool.begin().await?;
            if let Some(auth) = auth {
                apply_postgres_auth_context(&mut tx, auth).await?;
            }
            for sql in prelude {
                sqlx::query(sql).execute(&mut *tx).await?;
            }
            let sql = Self::normalize_sql(admission.0, 1);
            let mut query = sqlx::query(&sql);
            for value in admission.1 {
                query = bind_postgres_value(query, value);
            }
            if !query.fetch_all(&mut *tx).await?.is_empty() {
                tx.rollback().await?;
                return Ok(None);
            }
            let mut results = Vec::with_capacity(reads.len());
            for (sql, values) in reads {
                let sql = Self::normalize_sql(sql, 1);
                let mut query = sqlx::query(&sql);
                for value in *values {
                    query = bind_postgres_value(query, value);
                }
                match query.fetch_all(&mut *tx).await {
                    Ok(rows) => results.push(rows),
                    Err(error) => return Ok(Some(Err(error))),
                }
            }
            tx.commit().await?;
            Ok(Some(Ok(results)))
        })
    }

    fn try_get_i64(row: &Self::Row, column: &str) -> crate::Result<i64> {
        use sqlx::Row;
        row.try_get(column)
    }

    fn try_get_f64(row: &Self::Row, column: &str) -> crate::Result<f64> {
        use sqlx::Row;
        row.try_get(column)
    }

    fn try_get_string(row: &Self::Row, column: &str) -> crate::Result<String> {
        use sqlx::Row;
        row.try_get(column)
    }

    fn try_get_optional_i64(row: &Self::Row, column: &str) -> crate::Result<Option<i64>> {
        use sqlx::Row;
        row.try_get(column)
    }

    fn try_get_optional_f64(row: &Self::Row, column: &str) -> crate::Result<Option<f64>> {
        use sqlx::Row;
        row.try_get(column)
    }

    fn try_get_optional_string(row: &Self::Row, column: &str) -> crate::Result<Option<String>> {
        use sqlx::Row;
        row.try_get(column)
    }

    fn try_get_optional_bytes(row: &Self::Row, column: &str) -> crate::Result<Option<Vec<u8>>> {
        use sqlx::Row;
        row.try_get(column)
    }

    fn validate_keyset_row_value(
        row: &Self::Row,
        column: &str,
        bound: Option<&SqlValue>,
    ) -> crate::Result<()> {
        postgres_validate_keyset_row_value(row, column, bound)
    }
}

#[cfg(feature = "postgres")]
impl SqlxBackend for PostgresBackend {
    type Database = sqlx::Postgres;
    type QueryResult = sqlx::postgres::PgQueryResult;

    fn rows_affected(result: &Self::QueryResult) -> u64 {
        result.rows_affected()
    }

    fn fetch_rows_on<'e, E>(
        executor: E,
        sql: String,
        values: Vec<SqlValue>,
    ) -> BoxFuture<'e, crate::Result<Vec<Self::Row>>>
    where
        E: sqlx::Executor<'e, Database = Self::Database> + Send + 'e,
    {
        Box::pin(async move {
            let sql = Self::normalize_sql(&sql, 1);
            let mut query = sqlx::query(&sql);
            for value in &values {
                query = bind_postgres_value(query, value);
            }
            query.fetch_all(executor).await
        })
    }

    fn execute_with_binds<'a>(
        pool: &'a Self::Pool,
        sql: &'a str,
        values: &'a [SqlValue],
    ) -> BoxFuture<'a, crate::Result<Self::QueryResult>> {
        Box::pin(async move {
            super::ensure_sql_write_allowed()?;
            let sql = Self::normalize_sql(sql, 1);
            let mut query = sqlx::query(&sql);
            for value in values {
                query = bind_postgres_value(query, value);
            }
            query.execute(pool).await
        })
    }

    fn execute_with_binds_on<'e, E>(
        executor: E,
        sql: String,
        values: Vec<SqlValue>,
    ) -> BoxFuture<'e, crate::Result<Self::QueryResult>>
    where
        E: sqlx::Executor<'e, Database = Self::Database> + Send + 'e,
    {
        Box::pin(async move {
            super::ensure_sql_write_allowed()?;
            let sql = Self::normalize_sql(&sql, 1);
            let mut query = sqlx::query(&sql);
            for value in &values {
                query = bind_postgres_value(query, value);
            }
            query.execute(executor).await
        })
    }

    fn apply_auth_context_to_transaction<'a>(
        tx: &'a mut sqlx::Transaction<'_, Self::Database>,
        auth: Option<&'a DbAuthContext>,
    ) -> BoxFuture<'a, crate::Result<()>> {
        Box::pin(async move {
            if let Some(auth) = auth {
                apply_postgres_auth_context(tx, auth).await?;
            }
            Ok(())
        })
    }
}

#[cfg(feature = "postgres")]
impl WriteBackend for PostgresBackend {
    type WriteResult = sqlx::postgres::PgQueryResult;
    type Transaction<'pool> = sqlx::Transaction<'pool, sqlx::Postgres>;

    fn rows_affected(result: &Self::WriteResult) -> u64 {
        result.rows_affected()
    }

    fn execute_with_binds<'a>(
        pool: &'a Self::Pool,
        sql: &'a str,
        values: &'a [SqlValue],
    ) -> BoxFuture<'a, crate::Result<Self::WriteResult>> {
        <Self as SqlxBackend>::execute_with_binds(pool, sql, values)
    }

    fn begin_write_transaction<'a>(
        pool: &'a Self::Pool,
        mode: super::core::TransactionMode,
    ) -> BoxFuture<'a, crate::Result<Self::Transaction<'a>>> {
        Box::pin(async move {
            Self::begin_owned_write_transaction(pool, mode)
                .expect("this backend supports owned write transactions")
                .await
        })
    }

    fn begin_owned_write_transaction(
        pool: &Self::Pool,
        mode: super::core::TransactionMode,
    ) -> Option<BoxFuture<'_, crate::Result<Self::Transaction<'static>>>> {
        Some(Box::pin(async move {
            mode.require_write()?;
            super::ensure_sql_write_allowed()?;
            let mut transaction = pool.begin().await?;
            if mode == super::core::TransactionMode::StateMachine {
                sqlx::query("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE")
                    .execute(transaction.as_mut())
                    .await?;
            }
            Ok(transaction)
        }))
    }

    fn fetch_rows_in_transaction<'a>(
        transaction: &'a mut Self::Transaction<'_>,
        sql: &'a str,
        values: &'a [SqlValue],
    ) -> BoxFuture<'a, crate::Result<Vec<Self::Row>>> {
        let sql = sql.to_string();
        let values = values.to_vec();
        <Self as SqlxBackend>::fetch_rows_on(transaction.as_mut(), sql, values)
    }

    fn execute_in_transaction<'a>(
        transaction: &'a mut Self::Transaction<'_>,
        sql: &'a str,
        values: &'a [SqlValue],
    ) -> BoxFuture<'a, crate::Result<Self::WriteResult>> {
        let sql = sql.to_string();
        let values = values.to_vec();
        <Self as SqlxBackend>::execute_with_binds_on(transaction.as_mut(), sql, values)
    }

    fn apply_auth_context_to_write_transaction<'a>(
        transaction: &'a mut Self::Transaction<'_>,
        auth: Option<&'a DbAuthContext>,
    ) -> BoxFuture<'a, crate::Result<()>> {
        <Self as SqlxBackend>::apply_auth_context_to_transaction(transaction, auth)
    }

    fn commit_write_transaction<'a>(
        transaction: Self::Transaction<'a>,
    ) -> BoxFuture<'a, crate::Result<()>> {
        Box::pin(async move { transaction.commit().await })
    }

    fn rollback_write_transaction<'a>(
        transaction: Self::Transaction<'a>,
    ) -> BoxFuture<'a, crate::Result<()>> {
        Box::pin(async move { transaction.rollback().await })
    }

    fn is_retryable_write_error(error: &sqlx::Error) -> bool {
        error
            .as_database_error()
            .and_then(|error| error.code())
            .is_some_and(|code| matches!(code.as_ref(), "40001" | "40P01" | "55P03"))
    }
}
#[cfg(feature = "postgres")]
impl TransactionBackend for PostgresBackend {
    fn begin_read_snapshot(
        pool: &Self::Pool,
    ) -> BoxFuture<'_, Result<Self::Transaction<'_>, super::ReadSnapshotError>> {
        Box::pin(async move {
            pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
                .await
                .map_err(crate::db::classify_read_snapshot_error::<Self>)
        })
    }

    fn set_retention_context<'a>(
        tx: &'a mut Self::Transaction<'_>,
        table_name: &'a str,
    ) -> BoxFuture<'a, crate::Result<()>> {
        Box::pin(async move {
            sqlx::query("SELECT set_config('graphql_orm.retention_entity', $1, true)")
                .bind(table_name)
                .execute(tx.as_mut())
                .await?;
            Ok(())
        })
    }

    fn clear_retention_context<'a>(
        tx: &'a mut Self::Transaction<'_>,
    ) -> BoxFuture<'a, crate::Result<()>> {
        Box::pin(async move {
            sqlx::query("SELECT set_config('graphql_orm.retention_entity', '', true)")
                .execute(tx.as_mut())
                .await?;
            Ok(())
        })
    }
}
#[cfg(feature = "postgres")]
impl SubscriptionBackend for PostgresBackend {}

#[cfg(feature = "_mssql")]
impl OrmBackend for MssqlBackend {
    type Pool = crate::db::mssql::MssqlPool;
    type Row = crate::db::mssql::MssqlRow;

    const DIALECT: DatabaseBackend = DatabaseBackend::Mssql;
    const READ_ONLY: bool = true;

    fn pool_permits_entity_writes(pool: &Self::Pool) -> bool {
        pool.access_mode() == crate::db::mssql::MssqlAccessMode::ExternalWritable
    }

    fn validate_keyset_order(
        pool: &Self::Pool,
        order: &[super::KeysetOrderColumn],
    ) -> Result<(), crate::graphql::errors::OrmPublicError> {
        use crate::graphql::errors::{OrmErrorCode, OrmPublicError};

        if pool.options().get_typed_temporal_parameters()
            && order.iter().any(|column| column.is_temporal_text())
        {
            return Err(OrmPublicError::with_message(
                OrmErrorCode::InvalidInput,
                "SQL Server keyset order cannot include a String temporal field with native temporal parameters enabled",
            ));
        }
        Ok(())
    }

    fn fetch_rows<'a>(
        pool: &'a Self::Pool,
        sql: &'a str,
        values: &'a [SqlValue],
    ) -> BoxFuture<'a, crate::Result<Vec<Self::Row>>> {
        Box::pin(async move { pool.fetch_rows(sql, values).await })
    }

    fn try_get_i64(row: &Self::Row, column: &str) -> crate::Result<i64> {
        row.try_get(column)
    }

    fn try_get_f64(row: &Self::Row, column: &str) -> crate::Result<f64> {
        row.try_get(column)
    }

    fn try_get_string(row: &Self::Row, column: &str) -> crate::Result<String> {
        row.try_get(column)
    }

    fn try_get_optional_i64(row: &Self::Row, column: &str) -> crate::Result<Option<i64>> {
        <i64 as crate::db::mssql::MssqlScalar>::try_get_optional(row, column)
    }

    fn try_get_optional_f64(row: &Self::Row, column: &str) -> crate::Result<Option<f64>> {
        <f64 as crate::db::mssql::MssqlScalar>::try_get_optional(row, column)
    }

    fn try_get_optional_string(row: &Self::Row, column: &str) -> crate::Result<Option<String>> {
        <String as crate::db::mssql::MssqlScalar>::try_get_optional(row, column)
    }

    fn try_get_optional_bytes(row: &Self::Row, column: &str) -> crate::Result<Option<Vec<u8>>> {
        <Vec<u8> as crate::db::mssql::MssqlScalar>::try_get_optional(row, column)
    }

    fn validate_keyset_row_value(
        row: &Self::Row,
        column: &str,
        bound: Option<&SqlValue>,
    ) -> crate::Result<()> {
        let col = unquote_keyset_column(DatabaseBackend::Mssql, column);
        row.validate_keyset_value(&col, bound)
    }
}

#[cfg(feature = "_mssql")]
impl WriteBackend for MssqlBackend {
    type WriteResult = crate::db::mssql::MssqlWriteResult;
    type Transaction<'pool> = crate::db::mssql::MssqlTransaction;

    fn rows_affected(result: &Self::WriteResult) -> u64 {
        result.rows_affected()
    }

    fn execute_with_binds<'a>(
        pool: &'a Self::Pool,
        sql: &'a str,
        values: &'a [SqlValue],
    ) -> BoxFuture<'a, crate::Result<Self::WriteResult>> {
        Box::pin(async move { pool.execute(sql, values).await })
    }

    fn begin_write_transaction<'a>(
        pool: &'a Self::Pool,
        mode: super::core::TransactionMode,
    ) -> BoxFuture<'a, crate::Result<Self::Transaction<'a>>> {
        Box::pin(async move {
            Self::begin_owned_write_transaction(pool, mode)
                .expect("this backend supports owned write transactions")
                .await
        })
    }

    fn begin_owned_write_transaction(
        pool: &Self::Pool,
        mode: super::core::TransactionMode,
    ) -> Option<BoxFuture<'_, crate::Result<Self::Transaction<'static>>>> {
        Some(Box::pin(async move { pool.begin_transaction(mode).await }))
    }

    fn fetch_rows_in_transaction<'a>(
        transaction: &'a mut Self::Transaction<'_>,
        sql: &'a str,
        values: &'a [SqlValue],
    ) -> BoxFuture<'a, crate::Result<Vec<Self::Row>>> {
        Box::pin(async move { transaction.fetch_rows(sql, values).await })
    }

    fn execute_in_transaction<'a>(
        transaction: &'a mut Self::Transaction<'_>,
        sql: &'a str,
        values: &'a [SqlValue],
    ) -> BoxFuture<'a, crate::Result<Self::WriteResult>> {
        Box::pin(async move { transaction.execute(sql, values).await })
    }

    fn commit_write_transaction<'a>(
        transaction: Self::Transaction<'a>,
    ) -> BoxFuture<'a, crate::Result<()>> {
        Box::pin(async move { transaction.commit().await })
    }

    fn rollback_write_transaction<'a>(
        transaction: Self::Transaction<'a>,
    ) -> BoxFuture<'a, crate::Result<()>> {
        Box::pin(async move { transaction.rollback().await })
    }

    fn is_retryable_write_error(error: &sqlx::Error) -> bool {
        error
            .as_database_error()
            .and_then(|error| error.try_downcast_ref::<crate::db::mssql::MssqlServerError>())
            .is_some_and(crate::db::mssql::MssqlServerError::is_retryable)
    }
}

#[cfg(feature = "_mssql")]
impl TransactionBackend for MssqlBackend {
    fn begin_read_snapshot(
        pool: &Self::Pool,
    ) -> BoxFuture<'_, Result<Self::Transaction<'_>, super::ReadSnapshotError>> {
        Box::pin(async move { pool.begin_read_snapshot().await })
    }
}

#[cfg(feature = "_mssql")]
impl SubscriptionBackend for MssqlBackend {}

pub(in crate::graphql::orm) fn unquote_keyset_column(
    dialect: DatabaseBackend,
    column: &str,
) -> std::borrow::Cow<'_, str> {
    let trimmed = column.trim();
    match dialect {
        DatabaseBackend::Mssql => {
            let segment = trimmed.rsplit('.').next().unwrap_or(trimmed).trim();
            if let Some(inner) = segment.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                if inner.contains("]]") {
                    std::borrow::Cow::Owned(inner.replace("]]", "]"))
                } else {
                    std::borrow::Cow::Borrowed(inner)
                }
            } else {
                std::borrow::Cow::Borrowed(segment)
            }
        }
        _ => {
            let segment = if trimmed.ends_with('"') {
                // Walk backwards past a possibly-qualified quoted identifier.
                let bytes = trimmed.as_bytes();
                let mut i = bytes.len() - 1;
                let mut start = 0;
                while i > 0 {
                    i -= 1;
                    if bytes[i] == b'"' {
                        if i > 0 && bytes[i - 1] == b'"' {
                            i -= 1;
                        } else {
                            start = i;
                            break;
                        }
                    }
                }
                &trimmed[start..]
            } else {
                trimmed.rsplit('.').next().unwrap_or(trimmed).trim()
            };
            if let Some(inner) = segment.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                if inner.contains("\"\"") {
                    std::borrow::Cow::Owned(inner.replace("\"\"", "\""))
                } else {
                    std::borrow::Cow::Borrowed(inner)
                }
            } else {
                std::borrow::Cow::Borrowed(segment)
            }
        }
    }
}

/// Decode a required SQLite column, failing with [`sqlx::error::UnexpectedNullError`]
/// naming the column when the stored value is `NULL`.
///
/// `sqlx-sqlite` skips its type check for `NULL`, so direct `row.try_get::<T, _>`
/// calls for integers, floats, booleans, strings and byte vectors return a default
/// value instead of an error.
#[cfg(feature = "sqlite")]
#[doc(hidden)]
pub fn sqlite_try_get_required<T>(row: &sqlx::sqlite::SqliteRow, column: &str) -> crate::Result<T>
where
    for<'r> T: sqlx::Decode<'r, sqlx::Sqlite> + sqlx::Type<sqlx::Sqlite>,
{
    use sqlx::Row;
    row.try_get::<Option<T>, _>(column)?
        .ok_or_else(|| sqlx::Error::ColumnDecode {
            index: column.to_string(),
            source: Box::new(sqlx::error::UnexpectedNullError),
        })
}

#[cfg(feature = "sqlite")]
fn exact_f64_eq_i64(float: f64, int: i64) -> bool {
    float.is_finite()
        && float.fract() == 0.0
        && (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&float)
        && (float as i64) == int
        && (int as f64) == float
}

#[cfg(feature = "sqlite")]
fn sqlite_validate_keyset_row_value(
    row: &sqlx::sqlite::SqliteRow,
    column: &str,
    bound: Option<&SqlValue>,
) -> crate::Result<()> {
    use sqlx::{Row, TypeInfo, ValueRef};

    let col = unquote_keyset_column(DatabaseBackend::Sqlite, column);
    let col = col.as_ref();
    let raw = match row.try_get_raw(col) {
        Ok(raw) => raw,
        Err(sqlx::Error::ColumnNotFound(_)) => return Ok(()),
        Err(error) => return Err(error),
    };
    let mismatch = |reason: &'static str| sqlx::Error::ColumnDecode {
        index: col.to_string(),
        source: reason.into(),
    };
    let Some(bound) = bound else {
        return if raw.is_null() {
            Ok(())
        } else {
            Err(mismatch(
                "stored SQLite value is not NULL but keyset cursor value is NULL",
            ))
        };
    };
    if raw.is_null() {
        return Err(mismatch(
            "stored SQLite NULL does not match non-NULL keyset cursor value",
        ));
    }
    let storage = raw.type_info();
    let storage_name = storage.name();
    match bound.without_mssql_type() {
        SqlValue::Uuid(expected) => {
            if storage_name != "TEXT" {
                return Err(mismatch(
                    "SQLite UUID keyset column is not stored as TEXT; cursor would not compare equal",
                ));
            }
            let actual: &str = row.try_get_unchecked(col)?;
            let mut canonical = [0u8; 36];
            let canonical = expected.hyphenated().encode_lower(&mut canonical);
            if actual == canonical {
                Ok(())
            } else {
                Err(mismatch(
                    "SQLite UUID keyset column is not in canonical lowercase hyphenated text form",
                ))
            }
        }
        SqlValue::String(expected) | SqlValue::PgKeysetString(expected) => {
            if storage_name != "TEXT" {
                return Err(mismatch(
                    "SQLite text keyset column is not stored as TEXT; cursor would not compare equal",
                ));
            }
            let actual: &str = row.try_get_unchecked(col)?;
            if actual == expected.as_str() {
                Ok(())
            } else {
                Err(mismatch(
                    "SQLite text keyset value does not compare equal to its canonical cursor value",
                ))
            }
        }
        SqlValue::Temporal(expected) => {
            if storage_name != "TEXT" {
                return Err(mismatch(
                    "SQLite temporal keyset column is not stored as TEXT; cursor would not compare equal",
                ));
            }
            let actual: &str = row.try_get_unchecked(col)?;
            if actual == expected.as_text() {
                Ok(())
            } else {
                Err(mismatch(
                    "SQLite temporal keyset value does not compare equal to its canonical cursor value",
                ))
            }
        }
        SqlValue::Bool(expected) => {
            if storage_name != "INTEGER" {
                return Err(mismatch(
                    "SQLite boolean keyset column is not stored as INTEGER 0 or 1",
                ));
            }
            let actual: i64 = row.try_get_unchecked(col)?;
            if actual == i64::from(*expected) {
                Ok(())
            } else {
                Err(mismatch(
                    "SQLite boolean keyset value is neither 0 nor 1; cursor would not compare equal",
                ))
            }
        }
        SqlValue::Int(expected) => match storage_name {
            "INTEGER" => {
                let actual: i64 = row.try_get_unchecked(col)?;
                if actual == *expected {
                    Ok(())
                } else {
                    Err(mismatch(
                        "SQLite integer keyset value does not compare equal to its cursor value",
                    ))
                }
            }
            "REAL" => {
                let actual: f64 = row.try_get_unchecked(col)?;
                if exact_f64_eq_i64(actual, *expected) {
                    Ok(())
                } else {
                    Err(mismatch(
                        "SQLite numeric keyset value does not compare equal to its integer cursor value",
                    ))
                }
            }
            _ => Err(mismatch(
                "SQLite integer keyset column is not stored with numeric storage class",
            )),
        },
        SqlValue::Decimal(expected) => {
            let scaled = expected.scaled_i64();
            match storage_name {
                "INTEGER" => {
                    let actual: i64 = row.try_get_unchecked(col)?;
                    if actual == scaled {
                        Ok(())
                    } else {
                        Err(mismatch(
                            "SQLite decimal keyset value does not compare equal to its cursor value",
                        ))
                    }
                }
                "REAL" => {
                    let actual: f64 = row.try_get_unchecked(col)?;
                    if exact_f64_eq_i64(actual, scaled) {
                        Ok(())
                    } else {
                        Err(mismatch(
                            "SQLite decimal keyset value does not compare equal to its cursor value",
                        ))
                    }
                }
                _ => Err(mismatch(
                    "SQLite decimal keyset column is not stored as a scaled INTEGER",
                )),
            }
        }
        SqlValue::Float(expected) => {
            if !expected.is_finite() {
                return Err(mismatch(
                    "non-finite floating-point value cannot be used in a keyset cursor",
                ));
            }
            match storage_name {
                "REAL" => {
                    let actual: f64 = row.try_get_unchecked(col)?;
                    if actual == *expected {
                        Ok(())
                    } else {
                        Err(mismatch(
                            "SQLite floating-point keyset value lost precision when decoded and would not compare equal",
                        ))
                    }
                }
                "INTEGER" => {
                    let actual: i64 = row.try_get_unchecked(col)?;
                    if exact_f64_eq_i64(*expected, actual) {
                        Ok(())
                    } else {
                        Err(mismatch(
                            "SQLite integer stored in a floating-point keyset column lost precision when decoded",
                        ))
                    }
                }
                _ => Err(mismatch(
                    "SQLite floating-point keyset column is not stored with numeric storage class",
                )),
            }
        }
        SqlValue::Bytes(expected) => {
            if storage_name != "BLOB" {
                return Err(mismatch(
                    "SQLite binary keyset column is not stored as BLOB; cursor would not compare equal",
                ));
            }
            let actual: &[u8] = row.try_get_unchecked(col)?;
            if actual == expected.as_slice() {
                Ok(())
            } else {
                Err(mismatch(
                    "SQLite binary keyset value does not compare equal to its cursor value",
                ))
            }
        }
        _ => Ok(()),
    }
}

#[cfg(feature = "postgres")]
fn postgres_validate_keyset_row_value(
    row: &sqlx::postgres::PgRow,
    column: &str,
    bound: Option<&SqlValue>,
) -> crate::Result<()> {
    use sqlx::{Row, TypeInfo, ValueRef};

    let col = unquote_keyset_column(DatabaseBackend::Postgres, column);
    let col = col.as_ref();
    let raw = match row.try_get_raw(col) {
        Ok(raw) => raw,
        Err(sqlx::Error::ColumnNotFound(_)) => return Ok(()),
        Err(error) => return Err(error),
    };
    let mismatch = |reason: &'static str| sqlx::Error::ColumnDecode {
        index: col.to_string(),
        source: reason.into(),
    };
    let Some(bound) = bound else {
        return if raw.is_null() {
            Ok(())
        } else {
            Err(mismatch(
                "stored PostgreSQL value is not NULL but keyset cursor value is NULL",
            ))
        };
    };
    if raw.is_null() {
        return Err(mismatch(
            "stored PostgreSQL NULL does not match non-NULL keyset cursor value",
        ));
    }
    let type_info = raw.type_info();
    let type_name = type_info.name();
    match bound.without_mssql_type() {
        SqlValue::PgKeysetString(expected) => {
            if matches!(
                type_name,
                "DATE"
                    | "TIME"
                    | "TIMETZ"
                    | "TIMESTAMP"
                    | "TIMESTAMPTZ"
                    | "INT2"
                    | "INT4"
                    | "INT8"
                    | "FLOAT4"
                    | "FLOAT8"
                    | "NUMERIC"
                    | "UUID"
                    | "BOOL"
                    | "BYTEA"
            ) {
                return Ok(());
            }
            match raw.as_str() {
                Ok(actual) if actual == expected.as_str() => Ok(()),
                Ok(_) => Err(mismatch(
                    "decoded keyset string does not equal the stored PostgreSQL value",
                )),
                Err(_) => Ok(()),
            }
        }
        SqlValue::String(expected) => {
            if matches!(type_name, "BPCHAR" | "CHAR" | "CITEXT") {
                return Err(mismatch(
                    "PostgreSQL keyset text column compares under different rules than a TEXT cursor parameter",
                ));
            }
            if matches!(type_name, "TEXT" | "VARCHAR" | "NAME") {
                match raw.as_str() {
                    Ok(actual) if actual == expected.as_str() => Ok(()),
                    Ok(_) => Err(mismatch(
                        "decoded keyset string does not equal the stored PostgreSQL value",
                    )),
                    Err(_) => Ok(()),
                }
            } else {
                Ok(())
            }
        }
        SqlValue::Float(expected) => {
            if !expected.is_finite() {
                return Err(mismatch(
                    "non-finite floating-point value cannot be used in a keyset cursor",
                ));
            }
            match type_name {
                "FLOAT8" => {
                    let actual: f64 = row.try_get(col)?;
                    if actual == *expected {
                        Ok(())
                    } else {
                        Err(mismatch(
                            "PostgreSQL FLOAT8 keyset value lost precision when decoded and would not compare equal",
                        ))
                    }
                }
                "FLOAT4" => {
                    let actual: f32 = row.try_get(col)?;
                    if f64::from(actual) == *expected {
                        Ok(())
                    } else {
                        Err(mismatch(
                            "PostgreSQL FLOAT4 keyset value does not compare equal to its cursor value",
                        ))
                    }
                }
                _ => Ok(()),
            }
        }
        _ => Ok(()),
    }
}

#[cfg(feature = "sqlite")]
fn bind_sqlite_value<'q>(
    query: sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'q>>,
    value: &'q SqlValue,
) -> sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'q>> {
    match value {
        SqlValue::String(value) | SqlValue::PgKeysetString(value) => query.bind(value),
        SqlValue::Temporal(value) => {
            #[cfg(feature = "time")]
            if let Some(stamp) = value.time_offset() {
                return query.bind(CheckedOffsetDateTime(stamp));
            }
            query.bind(value.as_text())
        }
        #[cfg(feature = "time")]
        SqlValue::OffsetDateTimeNull => query.bind(Option::<CheckedOffsetDateTime>::None),
        SqlValue::StringNull => query.bind(Option::<String>::None),
        SqlValue::Bytes(value) => query.bind(value),
        SqlValue::BytesNull => query.bind(Option::<Vec<u8>>::None),
        SqlValue::Json(value) => query.bind(value.to_string()),
        SqlValue::JsonNull => query.bind(Option::<String>::None),
        SqlValue::Uuid(value) => query.bind(crate::db::sqlite_helpers::uuid_to_string(value)),
        SqlValue::UuidNull => query.bind(Option::<String>::None),
        SqlValue::Int(value) => query.bind(*value),
        SqlValue::IntNull => query.bind(Option::<i64>::None),
        SqlValue::Float(value) => query.bind(*value),
        SqlValue::FloatNull => query.bind(Option::<f64>::None),
        SqlValue::Decimal(value) => query.bind(value.scaled_i64()),
        SqlValue::DecimalNull(_) => query.bind(Option::<i64>::None),
        SqlValue::Bool(value) => query.bind(*value),
        SqlValue::BoolNull => query.bind(Option::<bool>::None),
        SqlValue::Null => query.bind(Option::<String>::None),
        SqlValue::MssqlTyped(typed) => bind_sqlite_value(query, typed.value()),
    }
}

/// Decode a chrono host timestamp, including the ORM's compatibility bind spelling.
#[cfg(all(feature = "sqlite", feature = "chrono"))]
#[doc(hidden)]
pub fn sqlite_chrono_datetime<T>(
    row: &sqlx::sqlite::SqliteRow,
    column: &str,
) -> crate::Result<Option<T>>
where
    T: for<'r> sqlx::Decode<'r, sqlx::Sqlite>
        + sqlx::Type<sqlx::Sqlite>
        + From<chrono::DateTime<chrono::FixedOffset>>,
{
    use sqlx::Row;

    row.try_get::<Option<T>, _>(column).or_else(|error| {
        row.try_get::<String, _>(column)
            .ok()
            .and_then(|text| parse_chrono_bind_text(&text))
            .map(|value| Some(T::from(value)))
            .ok_or(error)
    })
}

#[cfg(all(feature = "sqlite", feature = "chrono"))]
fn parse_chrono_bind_text(text: &str) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    if let Ok(value) = text.parse() {
        return Some(value);
    }
    // FixedOffset's Display includes seconds when the offset is not a whole minute.
    let (local, zone) = text.rsplit_once(' ')?;
    let local = chrono::NaiveDateTime::parse_from_str(local, "%Y-%m-%d %H:%M:%S%.f").ok()?;
    let offset = time::UtcOffset::parse(
        zone,
        time::macros::format_description!(
            "[offset_hour sign:mandatory]:[offset_minute]:[offset_second]"
        ),
    )
    .ok()?;
    let offset = chrono::FixedOffset::east_opt(offset.whole_seconds())?;
    local.and_local_timezone(offset).single()
}

#[cfg(feature = "postgres")]
async fn apply_postgres_auth_context(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    auth: &DbAuthContext,
) -> crate::Result<()> {
    let settings = auth.postgres_settings()?;
    if settings.is_empty() {
        return Ok(());
    }
    let projections = settings
        .iter()
        .enumerate()
        .map(|(index, _)| {
            let base = index * 2 + 1;
            format!("set_config(${base}, ${}, true)", base + 1)
        })
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!("SELECT {projections}");
    let mut query = sqlx::query(&sql);
    for (setting, value) in &settings {
        query = query.bind(*setting).bind(value);
    }
    query.execute(&mut **tx).await?;
    Ok(())
}

#[cfg(feature = "time")]
fn offset_datetime_utc(value: time::OffsetDateTime) -> Result<time::OffsetDateTime, &'static str> {
    let wire_year = 1..=9999;
    value
        .checked_to_offset(time::UtcOffset::UTC)
        .filter(|utc| wire_year.contains(&utc.year()) && wire_year.contains(&value.year()))
        .ok_or(
            "offset timestamp must be in years 0001 through 9999 before and after UTC conversion",
        )
}

/// Guard the generated resolver before the GraphQL scalar normalizes to UTC.
#[cfg(feature = "time")]
#[doc(hidden)]
pub fn validate_offset_datetime(value: time::OffsetDateTime) -> Result<(), &'static str> {
    offset_datetime_utc(value).map(|_| ())
}

/// Reject an out-of-range offset timestamp decoded by a generated entity.
#[cfg(feature = "time")]
#[doc(hidden)]
pub fn validate_decoded_offset_datetime(
    value: Option<time::OffsetDateTime>,
    column: &str,
) -> crate::Result<Option<time::OffsetDateTime>> {
    if let Some(value) = value {
        validate_offset_datetime(value).map_err(|error| sqlx::Error::ColumnDecode {
            index: column.to_owned(),
            source: error.into(),
        })?;
    }
    Ok(value)
}

#[cfg(all(feature = "time", any(feature = "sqlite", feature = "postgres")))]
struct CheckedOffsetDateTime(time::OffsetDateTime);

#[cfg(all(feature = "sqlite", feature = "time"))]
impl sqlx::Type<sqlx::Sqlite> for CheckedOffsetDateTime {
    fn type_info() -> sqlx::sqlite::SqliteTypeInfo {
        <time::OffsetDateTime as sqlx::Type<sqlx::Sqlite>>::type_info()
    }
}

#[cfg(all(feature = "sqlite", feature = "time"))]
impl sqlx::Encode<'_, sqlx::Sqlite> for CheckedOffsetDateTime {
    fn encode_by_ref(
        &self,
        buf: &mut Vec<sqlx::sqlite::SqliteArgumentValue<'_>>,
    ) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
        validate_offset_datetime(self.0)?;
        <time::OffsetDateTime as sqlx::Encode<sqlx::Sqlite>>::encode_by_ref(&self.0, buf)
    }
}

#[cfg(all(feature = "postgres", feature = "time"))]
impl sqlx::Type<sqlx::Postgres> for CheckedOffsetDateTime {
    fn type_info() -> sqlx::postgres::PgTypeInfo {
        <time::OffsetDateTime as sqlx::Type<sqlx::Postgres>>::type_info()
    }
}

#[cfg(all(feature = "postgres", feature = "time"))]
impl sqlx::Encode<'_, sqlx::Postgres> for CheckedOffsetDateTime {
    fn encode_by_ref(
        &self,
        buf: &mut sqlx::postgres::PgArgumentBuffer,
    ) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
        let utc = offset_datetime_utc(self.0)?;
        <time::OffsetDateTime as sqlx::Encode<sqlx::Postgres>>::encode_by_ref(&utc, buf)
    }
}

#[cfg(all(feature = "postgres", feature = "time"))]
impl<'r> sqlx::Decode<'r, sqlx::Postgres> for CheckedOffsetDateTime {
    fn decode(value: sqlx::postgres::PgValueRef<'r>) -> Result<Self, sqlx::error::BoxDynError> {
        let utc = match value.format() {
            sqlx::postgres::PgValueFormat::Text => {
                let text = value.as_str()?;
                if matches!(text, "infinity" | "-infinity") {
                    return Err("infinite PostgreSQL timestamp".into());
                }
                crate::temporal::postgres_text_timestamp(text)
            }
            sqlx::postgres::PgValueFormat::Binary => {
                let micros = <i64 as sqlx::Decode<sqlx::Postgres>>::decode(value)?;
                if matches!(micros, i64::MIN | i64::MAX) {
                    return Err("infinite PostgreSQL timestamp".into());
                }
                // SQLx adds the binary timestamp to the PostgreSQL epoch unchecked.
                crate::temporal::PgTimestamp::decode_binary(micros)
                    .and_then(|stamp| stamp.utc.to_time())
                    .map(time::PrimitiveDateTime::assume_utc)
            }
        }
        .ok_or("PostgreSQL timestamp is outside the time range")?;
        validate_offset_datetime(utc)?;
        Ok(Self(utc))
    }
}

/// Read an opted-in PostgreSQL timestamp with range-checked decoding.
#[cfg(all(feature = "postgres", feature = "time"))]
#[doc(hidden)]
pub fn postgres_offset_datetime(
    row: &sqlx::postgres::PgRow,
    column: &str,
) -> crate::Result<Option<time::OffsetDateTime>> {
    use sqlx::Row;
    row.try_get::<Option<CheckedOffsetDateTime>, _>(column)
        .map(|value| value.map(|value| value.0))
}

#[cfg(feature = "postgres")]
struct PgKeysetText<'a>(&'a str);

#[cfg(feature = "postgres")]
impl sqlx::Type<sqlx::Postgres> for PgKeysetText<'_> {
    fn type_info() -> sqlx::postgres::PgTypeInfo {
        sqlx::postgres::PgTypeInfo::with_oid(sqlx::postgres::types::Oid(0))
    }
}

#[cfg(feature = "postgres")]
impl sqlx::Encode<'_, sqlx::Postgres> for PgKeysetText<'_> {
    fn encode_by_ref(
        &self,
        buf: &mut sqlx::postgres::PgArgumentBuffer,
    ) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
        <&str as sqlx::Encode<sqlx::Postgres>>::encode_by_ref(&self.0, buf)
    }
}

#[cfg(feature = "postgres")]
pub(super) fn bind_postgres_value<'q>(
    query: sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>,
    value: &'q SqlValue,
) -> sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments> {
    match value {
        SqlValue::String(value) => query.bind(value),
        SqlValue::PgKeysetString(value) => query.bind(PgKeysetText(value)),
        SqlValue::Temporal(value) => {
            #[cfg(feature = "time")]
            if let Some(stamp) = value.time_offset() {
                return query.bind(CheckedOffsetDateTime(stamp));
            }
            match value.native_timestamp() {
                Some(timestamp) => query.bind(timestamp),
                None => query.bind(value.as_text()),
            }
        }
        #[cfg(feature = "time")]
        SqlValue::OffsetDateTimeNull => query.bind(Option::<CheckedOffsetDateTime>::None),
        SqlValue::StringNull => query.bind(Option::<String>::None),
        SqlValue::Bytes(value) => query.bind(value),
        SqlValue::BytesNull => query.bind(Option::<Vec<u8>>::None),
        SqlValue::Json(value) => query.bind(sqlx::types::Json(value.clone())),
        SqlValue::JsonNull => query.bind(Option::<sqlx::types::Json<serde_json::Value>>::None),
        SqlValue::Uuid(value) => query.bind(*value),
        SqlValue::UuidNull => query.bind(Option::<uuid::Uuid>::None),
        SqlValue::Int(value) => query.bind(*value),
        SqlValue::IntNull => query.bind(Option::<i64>::None),
        SqlValue::Float(value) => query.bind(*value),
        SqlValue::FloatNull => query.bind(Option::<f64>::None),
        SqlValue::Decimal(value) => query.bind(value.value()),
        SqlValue::DecimalNull(_) => query.bind(Option::<rust_decimal::Decimal>::None),
        SqlValue::Bool(value) => query.bind(*value),
        SqlValue::BoolNull => query.bind(Option::<bool>::None),
        SqlValue::Null => query.bind(Option::<String>::None),
        SqlValue::MssqlTyped(typed) => bind_postgres_value(query, typed.value()),
    }
}
