//! Generated rows for a test-owned database, inserted by one statement.

use graphql_orm::graphql::orm::{ColumnModel, WriteBackend};
use graphql_orm::prelude::Database;
#[cfg(feature = "_mssql")]
use graphql_orm::prelude::MssqlBackend as SeedBackend;
#[cfg(feature = "postgres")]
use graphql_orm::prelude::PostgresBackend as SeedBackend;
#[cfg(feature = "sqlite")]
use graphql_orm::prelude::SqliteBackend as SeedBackend;

/// The most rows [`seed_rows`] can generate.
const MAXIMUM_ROWS: i64 = 100_000;

/// Inserts rows `1..=rows`. `value` returns the SQL expression of one column,
/// given its position, in terms of the row number `i`; `None` selects a neutral
/// value that fits the column's type.
pub(crate) async fn seed_rows(
    database: &Database<SeedBackend>,
    table: &str,
    columns: &[ColumnModel],
    rows: i64,
    value: impl Fn(usize, &ColumnModel) -> Option<String>,
) {
    assert!(rows <= MAXIMUM_ROWS);
    let names = columns
        .iter()
        .map(|column| column.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let values = columns
        .iter()
        .enumerate()
        .map(|(position, column)| value(position, column).unwrap_or_else(|| neutral(column)))
        .collect::<Vec<_>>()
        .join(", ");
    // One digit table per decimal place: portable, and bounded by construction.
    let digits = "(SELECT 0 AS d UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 \
                  UNION ALL SELECT 4 UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 \
                  UNION ALL SELECT 8 UNION ALL SELECT 9)";
    execute(
        database,
        &format!(
            "INSERT INTO {table} ({names}) SELECT {values} FROM \
             (SELECT a.d + 10 * b.d + 100 * c.d + 1000 * e.d + 10000 * f.d + 1 AS i FROM {digits} a \
              CROSS JOIN {digits} b CROSS JOIN {digits} c CROSS JOIN {digits} e CROSS JOIN {digits} f) n WHERE i <= {rows}"
        ),
    )
    .await;
}

fn neutral(column: &ColumnModel) -> String {
    if column.nullable {
        "NULL".to_owned()
    } else if column.sql_type.to_ascii_uppercase().contains("INT") {
        "1".to_owned()
    } else {
        "'{}'".to_owned()
    }
}

/// A UUID for row `i`, different for every `column`.
pub(crate) fn row_uuid(column: usize) -> String {
    if cfg!(feature = "sqlite") {
        format!("printf('%08x-0000-4000-8000-%012x', i, {column})")
    } else if cfg!(feature = "postgres") {
        "gen_random_uuid()".to_owned()
    } else {
        "NEWID()".to_owned()
    }
}

pub(crate) async fn execute(database: &Database<SeedBackend>, sql: &str) {
    SeedBackend::execute_with_binds(database.pool(), sql, &[])
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

#[cfg(not(feature = "_mssql"))]
pub(crate) async fn query_uuids(
    database: &Database<SeedBackend>,
    sql: &str,
) -> Vec<graphql_orm::uuid::Uuid> {
    #[cfg(feature = "sqlite")]
    {
        graphql_orm::sqlx::query_scalar::<_, String>(sql)
            .fetch_all(database.pool())
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
            .into_iter()
            .map(|id| graphql_orm::uuid::Uuid::parse_str(&id).unwrap())
            .collect()
    }
    #[cfg(feature = "postgres")]
    {
        graphql_orm::sqlx::query_scalar::<_, graphql_orm::uuid::Uuid>(sql)
            .fetch_all(database.pool())
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
    }
}

#[cfg(not(feature = "_mssql"))]
pub(crate) async fn query_first_column_uuids(
    database: &Database<SeedBackend>,
    sql: &str,
) -> Vec<graphql_orm::uuid::Uuid> {
    use graphql_orm::sqlx::Row as _;
    #[cfg(feature = "sqlite")]
    {
        graphql_orm::sqlx::query(sql)
            .fetch_all(database.pool())
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
            .into_iter()
            .map(|row| graphql_orm::uuid::Uuid::parse_str(&row.get::<String, _>(0)).unwrap())
            .collect()
    }
    #[cfg(feature = "postgres")]
    {
        graphql_orm::sqlx::query(sql)
            .fetch_all(database.pool())
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
            .into_iter()
            .map(|row| row.get::<graphql_orm::uuid::Uuid, _>(0))
            .collect()
    }
}

/// Gives the planner current statistics for `table`.
pub(crate) async fn refresh_statistics(database: &Database<SeedBackend>, table: &str) {
    execute(
        database,
        &if cfg!(feature = "_mssql") {
            format!("UPDATE STATISTICS {table} WITH FULLSCAN")
        } else {
            format!("ANALYZE {table}")
        },
    )
    .await;
}
