//! Physical plans of statements the ORM rendered, read from a test-owned
//! database.

#[cfg(not(feature = "_mssql"))]
use graphql_orm::graphql::orm::OrmBackend;
use graphql_orm::prelude::Database;
#[cfg(feature = "_mssql")]
use graphql_orm::prelude::MssqlBackend as PlanBackend;
#[cfg(feature = "postgres")]
use graphql_orm::prelude::PostgresBackend as PlanBackend;
#[cfg(feature = "sqlite")]
use graphql_orm::prelude::SqliteBackend as PlanBackend;

/// Explains `sql` with `literals` in place of its binds, in bind order.
/// PostgreSQL also runs it, so the plan reports the rows actually read.
#[cfg(not(feature = "_mssql"))]
pub(crate) async fn query_plan(
    database: &Database<PlanBackend>,
    sql: &str,
    literals: &[String],
) -> Option<String> {
    use graphql_orm::sqlx::Row as _;

    let mut bound = sql.to_owned();
    for (index, literal) in literals.iter().enumerate() {
        bound = bound.replacen(&PlanBackend::placeholder(index + 1), literal, 1);
    }
    let (explain, detail) = if cfg!(feature = "sqlite") {
        ("EXPLAIN QUERY PLAN", "detail")
    } else {
        ("EXPLAIN (ANALYZE, TIMING OFF, SUMMARY OFF)", "QUERY PLAN")
    };
    let plan = PlanBackend::fetch_rows(database.pool(), &format!("{explain} {bound}"), &[])
        .await
        .unwrap_or_else(|error| panic!("{bound}: {error}"))
        .iter()
        .map(|row| row.try_get::<String, _>(detail).expect("plan line"))
        .collect::<Vec<_>>()
        .join("\n");
    Some(plan)
}

/// Reads the plan SQL Server cached when it last ran exactly `sql`, or `None`
/// if the server has evicted it since: run the statement again and retry.
#[cfg(feature = "_mssql")]
pub(crate) async fn query_plan(
    database: &Database<PlanBackend>,
    sql: &str,
    _literals: &[String],
) -> Option<String> {
    database
        .pool()
        .fetch_rows(
            "SELECT TOP (1) p.query_plan
             FROM sys.dm_exec_query_stats AS q
             CROSS APPLY sys.dm_exec_sql_text(q.sql_handle) AS s
             CROSS APPLY sys.dm_exec_text_query_plan(q.plan_handle,
                q.statement_start_offset, q.statement_end_offset) AS p
             WHERE CHARINDEX(@P1, s.text) > 0 AND s.text NOT LIKE N'%dm_exec_query_stats%'
                AND p.query_plan IS NOT NULL
             ORDER BY q.last_execution_time DESC",
            &[graphql_orm::graphql::orm::SqlValue::String(sql.to_owned())],
        )
        .await
        .expect("plan cache should read")
        .first()
        .map(|row| row.try_get(0).expect("plan text"))
}
