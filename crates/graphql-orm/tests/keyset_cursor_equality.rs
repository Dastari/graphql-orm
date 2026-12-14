//! A keyset traversal visits every row exactly once, in the order of the database,
//! whatever form the stored order values have (#1525).

#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]

#[cfg(feature = "_mssql")]
#[allow(dead_code)]
#[path = "support/owned_mssql.rs"]
mod owned_mssql;
#[cfg(feature = "postgres")]
#[allow(dead_code)]
#[path = "support/owned_postgres.rs"]
mod owned_postgres;

use graphql_orm::graphql::orm::{AuthorizedKeysetEntity, EntityAccessSurface, ReadVisibility};
use graphql_orm::graphql::pagination::{KeysetValue, decode_keyset_cursor, encode_keyset_cursor};
use graphql_orm::prelude::*;
use graphql_orm::uuid::Uuid;
use std::sync::{Arc, Mutex};

macro_rules! entity {
    ($name:ident, $table:literal, $plural:literal, $keyset:literal, { $($body:tt)* }) => {
        #[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
        #[cfg_attr(feature = "sqlite", graphql_entity(backend = "sqlite", table = $table, plural = $plural, keyset = $keyset, auth = "none"))]
        #[cfg_attr(feature = "postgres", graphql_entity(backend = "postgres", table = $table, plural = $plural, keyset = $keyset, auth = "none"))]
        #[cfg_attr(feature = "_mssql", graphql_entity(backend = "mssql", table = $table, plural = $plural, keyset = $keyset, auth = "none", schema_policy = "external_writable"))]
        struct $name { $($body)* }
    };
}

entity!(UuidRow, "uuid_rows", "UuidRows", "id asc", {
    #[primary_key] #[graphql_orm(auto_generated = false)] #[sortable] id: Uuid,
    #[sortable] rank: i64,
});
entity!(RankedRow, "uuid_rows", "RankedRows", "rank desc, id asc", {
    #[primary_key] #[graphql_orm(auto_generated = false)] #[sortable] id: Uuid,
    #[sortable] rank: i64,
});
entity!(IntRow, "num_rows", "IntRows", "n asc, id asc", {
    #[primary_key] #[graphql_orm(auto_generated = false)] #[sortable] id: String,
    #[sortable] n: i64,
});
entity!(DoubleRow, "num_rows", "DoubleRows", "n asc, id asc", {
    #[primary_key] #[graphql_orm(auto_generated = false)] #[sortable] id: String,
    #[sortable] n: f64,
});
entity!(FloatRow, "num_rows", "FloatRows", "n asc, id asc", {
    #[primary_key] #[graphql_orm(auto_generated = false)] #[sortable] id: String,
    #[sortable] n: f32,
});
entity!(BoolRow, "num_rows", "BoolRows", "n asc, id asc", {
    #[primary_key] #[graphql_orm(auto_generated = false)] #[sortable] id: String,
    #[sortable] n: bool,
});
entity!(TextRow, "text_rows", "TextRows", "label asc, id asc", {
    #[primary_key] #[graphql_orm(auto_generated = false)] #[sortable] id: String,
    #[filterable(type = "number")] scope: i64,
    #[sortable] label: String,
});
entity!(NullableTextRow, "text_rows", "NullableTextRows", "label asc, id asc", {
    #[primary_key] #[graphql_orm(auto_generated = false)] #[sortable] id: String,
    #[sortable] label: Option<String>,
});
fn masked(value: String) -> String {
    format!("{}...", &value[..1])
}
entity!(MaskedRow, "text_rows", "MaskedRows", "label asc, id asc", {
    #[primary_key] #[graphql_orm(auto_generated = false)] #[sortable] id: String,
    #[transform(read = "masked")] #[sortable] label: String,
});
fn tidied(value: String) -> String {
    value.trim_end().to_lowercase()
}
entity!(TidiedRow, "text_rows", "TidiedRows", "label asc, id asc", {
    #[primary_key] #[graphql_orm(auto_generated = false)] #[sortable] id: String,
    #[transform(read = "tidied")] #[sortable] label: String,
});
#[cfg(feature = "_mssql")]
entity!(VarcharRow, "varchar_rows", "VarcharRows", "label asc, id asc", {
    #[primary_key] #[graphql_orm(auto_generated = false, mssql_type = "VARCHAR(40)")] #[sortable] id: String,
    #[graphql_orm(mssql_type = "VARCHAR(40)")] #[sortable] label: String,
});
#[cfg(feature = "_mssql")]
entity!(CharRow, "varchar_rows", "CharRows", "label asc, id asc", {
    #[primary_key] #[graphql_orm(auto_generated = false, mssql_type = "VARCHAR(40)")] #[sortable] id: String,
    #[graphql_orm(mssql_type = "CHAR(10)")] #[sortable] label: String,
});
#[cfg(feature = "_mssql")]
entity!(DateRow, "date_rows", "DateRows", "at asc, id asc", {
    #[primary_key] #[graphql_orm(auto_generated = false)] #[sortable] id: String,
    #[graphql_orm(mssql_type = "DATETIME")] #[filterable(type = "date")] #[sortable] at: String,
});

#[cfg(feature = "sqlite")]
schema_roots! { backend: "sqlite", query_custom_ops: [], entities: [UuidRow, RankedRow, IntRow, DoubleRow, FloatRow, BoolRow, TextRow, NullableTextRow, MaskedRow, TidiedRow] }
#[cfg(feature = "postgres")]
schema_roots! { backend: "postgres", query_custom_ops: [], entities: [UuidRow, RankedRow, IntRow, DoubleRow, FloatRow, BoolRow, TextRow, NullableTextRow, MaskedRow, TidiedRow] }
#[cfg(feature = "_mssql")]
schema_roots! { backend: "mssql", schema_policy: "external_writable", query_custom_ops: [], entities: [UuidRow, RankedRow, IntRow, DoubleRow, FloatRow, BoolRow, TextRow, NullableTextRow, MaskedRow, TidiedRow, VarcharRow, CharRow, DateRow] }

struct Owned {
    db: Database,
    #[cfg(feature = "postgres")]
    owner: owned_postgres::OwnedPostgres,
    #[cfg(feature = "_mssql")]
    owner: owned_mssql::OwnedSqlServer,
}

#[cfg(feature = "_mssql")]
async fn connect(url: &str) -> Database {
    let pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(url)
        .await
        .unwrap();
    Database::builder(pool)
        .schema_policy(SchemaPolicy::ExternalWritable)
        .build()
        .with_authorized_scan_config(scan_config(10))
}

fn scan_config(batch: u32) -> AuthorizedScanConfig {
    AuthorizedScanConfig::new([7; 32], batch, 5000)
}

impl Owned {
    async fn start() -> Self {
        #[cfg(feature = "sqlite")]
        return Self {
            db: Database::connect_sqlite("sqlite::memory:")
                .await
                .unwrap()
                .with_authorized_scan_config(scan_config(10)),
        };
        #[cfg(feature = "postgres")]
        {
            let owner = owned_postgres::OwnedPostgres::start("keyset-cursor-eq").unwrap();
            // Tables change their column types between cases, so no prepared statement
            // may outlive one.
            let options: graphql_orm::sqlx::postgres::PgConnectOptions = owner.url.parse().unwrap();
            let pool = graphql_orm::sqlx::postgres::PgPoolOptions::new()
                .max_connections(2)
                .connect_with(options.statement_cache_capacity(0))
                .await
                .unwrap();
            Self {
                db: Database::new(pool).with_authorized_scan_config(scan_config(10)),
                owner,
            }
        }
        #[cfg(feature = "_mssql")]
        {
            let owner = owned_mssql::OwnedSqlServer::start().await.unwrap();
            Self {
                db: connect(&owner.connection_string).await,
                owner,
            }
        }
    }

    #[allow(unused_mut)]
    fn finish(mut self) {
        #[cfg(not(feature = "sqlite"))]
        self.owner.cleanup().unwrap();
    }
}

async fn execute(db: &Database, sql: &str) {
    for statement in sql.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        <DefaultBackend as WriteBackend>::execute_with_binds(db.pool(), statement, &[])
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }
}

/// Create `table` with a text `id` and `column`, and one row `r0`, `r1`, ... per value.
async fn create(db: &Database, table: &str, column: &str, values: &[&str]) {
    let id = if cfg!(feature = "_mssql") {
        "NVARCHAR(40)"
    } else {
        "TEXT"
    };
    let rows = values
        .iter()
        .enumerate()
        .map(|(i, value)| format!("('r{i}', {value})"))
        .collect::<Vec<_>>()
        .join(", ");
    execute(
        db,
        &format!(
            "DROP TABLE IF EXISTS {table};
             CREATE TABLE {table} (id {id} NOT NULL PRIMARY KEY, {column});
             INSERT INTO {table} VALUES {rows}"
        ),
    )
    .await;
}

fn window(size: i64, backward: bool, cursor: Option<String>) -> KeysetConnectionInput {
    if backward {
        KeysetConnectionInput {
            last: Some(size),
            before: cursor,
            ..Default::default()
        }
    } else {
        KeysetConnectionInput {
            first: Some(size),
            after: cursor,
            ..Default::default()
        }
    }
}

/// Follow a connection to its end. Panics when it does not end.
async fn walk<T>(
    size: i64,
    backward: bool,
    mut fetch: impl AsyncFnMut(KeysetConnectionInput) -> Result<Connection<T>, String>,
    id: impl Fn(&T) -> String,
) -> Result<Vec<String>, String> {
    let mut seen = Vec::new();
    let mut cursor = None;
    for step in 0..40 {
        let page = fetch(window(size, backward, cursor)).await?;
        let ids = page.edges.iter().map(|edge| id(&edge.node));
        let info = &page.page_info;
        let (more, opposite) = if backward {
            seen.splice(0..0, ids);
            (info.has_previous_page, info.has_next_page)
        } else {
            seen.extend(ids);
            (info.has_next_page, info.has_previous_page)
        };
        assert_eq!(opposite, step > 0, "rows behind page {step}");
        if !more {
            return Ok(seen);
        }
        cursor = if backward {
            page.page_info.start_cursor
        } else {
            page.page_info.end_cursor
        };
    }
    panic!("the traversal does not end: {seen:?}");
}

async fn walk_scan<T>(db: &Database, size: i64, id: impl Fn(&T) -> String) -> Vec<String>
where
    T: AuthorizedKeysetEntity + FromSqlRow<DefaultBackend> + Clone + Send + Sync + 'static,
{
    let mut seen = Vec::new();
    let mut after = None;
    for _ in 0..40 {
        let input = AuthorizedScanInput {
            limit: Some(size),
            after,
            ..Default::default()
        };
        let page = EntityQuery::<T>::new()
            .fetch_authorized_scan(db, None, None, input)
            .await
            .unwrap();
        seen.extend(page.nodes.iter().map(&id));
        after = page.page_info.continuation;
        if after.is_none() {
            return seen;
        }
    }
    panic!("the scan does not end: {seen:?}");
}

fn message(error: graphql_orm::async_graphql::Error) -> String {
    format!("{} {:?}", error.message, error.extensions)
}

/// Every page size and direction, on the pool and in a transaction, and every scan
/// visits the rows of one large page, each once and in the same order.
macro_rules! assert_pages {
    ($db:expr, $entity:ty, $filter:ty, $rows:expr, $context:expr) => {{
        let (db, rows, context) = (&$db, $rows, $context);
        let id = |row: &$entity| row.id.to_string();
        let pool = async |input| {
            EntityQuery::<$entity>::new()
                .fetch_authorized_keyset_connection(db, None, None, input)
                .await
                .map_err(message)
        };
        let expected = walk(50, false, pool, id).await.unwrap();
        assert_eq!(expected.len(), rows, "{context}: {expected:?}");
        for size in [1, 2, 5, 50] {
            for backward in [false, true] {
                let seen = walk(size, backward, pool, id).await;
                assert_eq!(
                    seen.as_ref(),
                    Ok(&expected),
                    "{context}, {size}, {backward}"
                );
                let transaction = async |input| {
                    db.transaction(TransactionMode::StateMachine, |tx| {
                        Box::pin(async move {
                            tx.keyset_connection_page::<$entity>(<$filter>::default(), input)
                                .await
                        })
                    })
                    .await
                    .map_err(|error| format!("{error:?}"))
                };
                let seen = walk(size, backward, transaction, id).await;
                assert_eq!(
                    seen.as_ref(),
                    Ok(&expected),
                    "{context}, {size}, {backward}, tx"
                );
            }
            let seen = walk_scan::<$entity>(db, size, id).await;
            assert_eq!(seen, expected, "{context}, {size}, scan");
        }
    }};
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_pages_rows_in_every_stored_form() {
    let owned = Owned::start().await;
    let db = &owned.db;
    for (context, ids) in [
        (
            "upper-case UUIDs",
            [
                "'0AABCDEF-0000-4000-8000-00000000ABCD'",
                "'1AABCDEF-0000-4000-8000-00000000ABCD'",
                "'2AABCDEF-0000-4000-8000-00000000ABCD'",
                "'3AABCDEF-0000-4000-8000-00000000ABCD'",
            ],
        ),
        (
            "one upper-case UUID",
            [
                "'00000000-0000-4000-8000-00000000000a'",
                "'10000000-0000-4000-8000-00000000000A'",
                "'20000000-0000-4000-8000-00000000000a'",
                "'30000000-0000-4000-8000-00000000000a'",
            ],
        ),
        (
            "UUIDs that differ in case only before the last digits",
            [
                "'ABCDEF00-0000-4000-8000-000000000001'",
                "'abcdef00-0000-4000-8000-000000000002'",
                "'ABCDEF00-0000-4000-8000-000000000003'",
                "'abcdef00-0000-4000-8000-000000000004'",
            ],
        ),
        (
            "unhyphenated UUIDs",
            [
                "'00000000000040008000000000000001'",
                "'00000000000040008000000000000002'",
                "'00000000000040008000000000000003'",
                "'00000000000040008000000000000004'",
            ],
        ),
    ] {
        for ranks in [[0, 1, 2, 3], [0, 0, 1, 1]] {
            execute(
                db,
                "DROP TABLE IF EXISTS uuid_rows;
                 CREATE TABLE uuid_rows (id TEXT NOT NULL PRIMARY KEY, rank INTEGER NOT NULL)",
            )
            .await;
            for (id, rank) in ids.iter().zip(ranks) {
                execute(db, &format!("INSERT INTO uuid_rows VALUES ({id}, {rank})")).await;
            }
            assert_pages!(db, UuidRow, UuidRowWhereInput, 4, context);
            assert_pages!(db, RankedRow, RankedRowWhereInput, 4, context);
        }
    }

    let infinities = ["-1e999", "0.1", "1.5", "1e999", "1e999", "-0.0", "0.0"];
    create(db, "num_rows", "n REAL NOT NULL", &infinities).await;
    assert_pages!(db, DoubleRow, DoubleRowWhereInput, 7, "infinities");
    let literals = ["0.1", "0.2", "0.3", "0.7", "0.1"];
    create(db, "num_rows", "n REAL NOT NULL", &literals).await;
    assert_pages!(db, FloatRow, FloatRowWhereInput, 5, "f32 over REAL");
    let flags = ["0", "TRUE", "-1", "2", "-1", "0"];
    create(db, "num_rows", "n BOOLEAN NOT NULL", &flags).await;
    assert_pages!(db, BoolRow, BoolRowWhereInput, 6, "bool over any integer");
    let numbers = ["-150", "0", "1250", "1250"];
    create(db, "num_rows", "n INTEGER NOT NULL", &numbers).await;
    assert_pages!(db, IntRow, IntRowWhereInput, 4, "integers");

    for collation in ["BINARY", "RTRIM", "NOCASE"] {
        let text = ["1, 'x'", "1, 'x  '", "1, 'é'", "1, ''", "1, 'X'"];
        let column = format!("scope INTEGER NOT NULL, label VARCHAR(10) COLLATE {collation}");
        create(db, "text_rows", &column, &text).await;
        assert_pages!(db, TextRow, TextRowWhereInput, 5, collation);
        execute(
            db,
            "INSERT INTO text_rows VALUES ('n1', 1, NULL), ('n2', 1, NULL)",
        )
        .await;
        assert_pages!(db, NullableTextRow, NullableTextRowWhereInput, 7, collation);
    }
    owned.finish();
}

#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "requires a disposable database container"]
async fn postgres_pages_rows_in_every_stored_form() {
    let owned = Owned::start().await;
    let db = &owned.db;
    let infinities = [
        "'-Infinity'",
        "0.1",
        "1.5",
        "'Infinity'",
        "'NaN'",
        "'NaN'",
        "-0.0",
        "0.0",
    ];
    create(db, "num_rows", "n FLOAT8 NOT NULL", &infinities).await;
    assert_pages!(db, DoubleRow, DoubleRowWhereInput, 8, "infinities and NaN");
    create(
        db,
        "num_rows",
        "n FLOAT4 NOT NULL",
        &["0.1", "0.2", "0.3", "0.7"],
    )
    .await;
    assert_pages!(db, FloatRow, FloatRowWhereInput, 4, "f32");

    execute(
        db,
        "CREATE EXTENSION IF NOT EXISTS citext;
         CREATE DOMAIN short_text AS VARCHAR(8);
         CREATE DOMAIN char_text AS CHAR(6);
         CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)",
    )
    .await;
    for ty in [
        "TEXT",
        "VARCHAR(8)",
        "CHAR(6)",
        "CHAR(6) COLLATE \"C\"",
        "NAME",
        "CITEXT",
        "short_text",
        "char_text",
        "TEXT COLLATE ci",
        "CHAR(6) COLLATE ci",
    ] {
        let words = ["1, 'alpha'", "1, 'Alpha'", "1, 'beta'", "1, 'x'", "1, 'x '"];
        create(
            db,
            "text_rows",
            &format!("scope BIGINT NOT NULL, label {ty}"),
            &words,
        )
        .await;
        assert_pages!(db, TextRow, TextRowWhereInput, 5, ty);
        execute(
            db,
            "INSERT INTO text_rows VALUES ('n1', 1, NULL), ('n2', 1, NULL)",
        )
        .await;
        assert_pages!(db, NullableTextRow, NullableTextRowWhereInput, 7, ty);
    }
    owned.finish();
}

#[cfg(feature = "_mssql")]
#[tokio::test]
#[ignore = "requires a disposable database container"]
async fn mssql_pages_rows_in_every_stored_form() {
    const LATIN: [&str; 13] = [
        "N'a-b'",
        "N'aa'",
        "N'ab'",
        "N'café'",
        "N'A'",
        "N'a '",
        "N'a'",
        "N'cafe'",
        "N'Straße'",
        "N'strasse'",
        "N'€5'",
        "N'a''b'",
        "N'a b'",
    ];
    const CYRILLIC: [&str; 5] = ["N'alpha'", "N'привет'", "N'мир'", "N'Яблоко'", "N'Привет'"];
    const POLISH: [&str; 5] = ["N'alpha'", "N'żółw'", "N'łoś'", "N'zeta'", "N'Zoo'"];
    let owned = Owned::start().await;
    let db = &owned.db;

    // The live column decides the code page and the collation, not the database or
    // the declared type.
    let long = format!("'{}'", "x".repeat(50));
    let wide = ["'a'", "'b'", long.as_str(), "N'é'"];
    for (column, values) in [
        (
            "VARCHAR(40) COLLATE SQL_Latin1_General_CP1_CI_AS",
            &LATIN[..],
        ),
        ("VARCHAR(40) COLLATE Latin1_General_CI_AS", &LATIN),
        ("VARCHAR(40) COLLATE Latin1_General_BIN2", &LATIN),
        (
            "VARCHAR(40) COLLATE SQL_Latin1_General_CP1251_CI_AS",
            &CYRILLIC,
        ),
        ("VARCHAR(40) COLLATE Cyrillic_General_CI_AS", &CYRILLIC),
        ("VARCHAR(40) COLLATE Polish_CI_AS", &POLISH),
        (
            "VARCHAR(80) COLLATE Latin1_General_100_CI_AS_SC_UTF8",
            &POLISH,
        ),
        ("NVARCHAR(40) COLLATE Latin1_General_CI_AS", &POLISH),
        ("VARCHAR(100) COLLATE SQL_Latin1_General_CP1_CI_AS", &wide),
        ("VARCHAR(MAX) COLLATE SQL_Latin1_General_CP1_CI_AS", &LATIN),
        ("CHAR(10) COLLATE SQL_Latin1_General_CP1_CI_AS", &LATIN),
    ] {
        create(
            db,
            "varchar_rows",
            &format!("label {column} NOT NULL"),
            values,
        )
        .await;
        assert_pages!(db, VarcharRow, VarcharRowWhereInput, values.len(), column);
        assert_pages!(db, CharRow, CharRowWhereInput, values.len(), column);
    }
    execute(
        db,
        "CREATE DATABASE utf8_default COLLATE Latin1_General_100_CI_AS_SC_UTF8",
    )
    .await;
    let server = owned.owner.connection_string.split(';').filter(|part| {
        let key = part.split('=').next().unwrap().trim().to_lowercase();
        !["", "database", "initial catalog"].contains(&key.as_str())
    });
    let url = server
        .chain(["database=utf8_default"])
        .collect::<Vec<_>>()
        .join(";");
    let utf8 = connect(&url).await;
    utf8.pool().install_restore_marker().await.unwrap();
    let full = format!("N'{}é'", "b".repeat(39));
    let values = ["'a'", full.as_str(), "'c'"];
    let column = "label VARCHAR(40) COLLATE SQL_Latin1_General_CP1_CI_AS NOT NULL";
    create(&utf8, "varchar_rows", column, &values).await;
    assert_pages!(utf8, VarcharRow, VarcharRowWhereInput, 3, "UTF-8 database");
    create(&utf8, "varchar_rows", "label VARCHAR(40) NOT NULL", &POLISH).await;
    assert_pages!(
        utf8,
        VarcharRow,
        VarcharRowWhereInput,
        5,
        "UTF-8 database, default"
    );

    // A column without a declared type is compared as NVARCHAR, whatever it is.
    for (column, values) in [
        ("NVARCHAR(40)", &LATIN[..]),
        ("NCHAR(10)", &LATIN),
        ("VARCHAR(40) COLLATE Cyrillic_General_CI_AS", &CYRILLIC),
    ] {
        let values: Vec<String> = values.iter().map(|value| format!("1, {value}")).collect();
        let values: Vec<&str> = values.iter().map(String::as_str).collect();
        let columns = format!("scope BIGINT NOT NULL, label {column}");
        create(db, "text_rows", &columns, &values).await;
        assert_pages!(db, TextRow, TextRowWhereInput, values.len(), column);
        execute(
            db,
            "INSERT INTO text_rows VALUES ('n1', 1, NULL), ('n2', 1, NULL)",
        )
        .await;
        let rows = values.len() + 2;
        assert_pages!(db, NullableTextRow, NullableTextRowWhereInput, rows, column);
    }

    for ty in ["BIT", "INT", "SMALLINT"] {
        create(
            db,
            "num_rows",
            &format!("n {ty} NOT NULL"),
            &["0", "-1", "-1", "0"],
        )
        .await;
        assert_pages!(db, BoolRow, BoolRowWhereInput, 4, ty);
    }
    let numbers = ["0.1", "1.5", "2.3333", "100.07", "-5.01", "0.1"];
    for ty in ["FLOAT", "REAL", "MONEY", "SMALLMONEY"] {
        create(db, "num_rows", &format!("n {ty} NOT NULL"), &numbers).await;
        assert_pages!(db, DoubleRow, DoubleRowWhereInput, 6, ty);
    }
    create(db, "num_rows", "n REAL NOT NULL", &numbers).await;
    assert_pages!(db, FloatRow, FloatRowWhereInput, 6, "f32");
    let dates = [
        "'2024-01-01T00:00:00.003'",
        "'2024-01-01T00:00:00.007'",
        "'2024-03-01T10:11:12.997'",
        "'2024-03-01T10:11:12.997'",
    ];
    for ty in [
        "DATETIME",
        "SMALLDATETIME",
        "DATETIME2(7)",
        "DATE",
        "DATETIMEOFFSET(7)",
    ] {
        create(db, "date_rows", &format!("at {ty} NOT NULL"), &dates).await;
        assert_pages!(db, DateRow, DateRowWhereInput, 4, ty);
    }

    // No statement grows with the page: SQL Server allows 2,100 parameters.
    create(db, "varchar_rows", "label VARCHAR(40) NOT NULL", &["'a'"]).await;
    execute(
        db,
        "INSERT INTO varchar_rows SELECT TOP 2200 'é' + CAST(ROW_NUMBER() OVER (ORDER BY (SELECT 1)) AS VARCHAR(10)), 'ü' FROM sys.all_columns a CROSS JOIN sys.all_columns b",
    )
    .await;
    let mut after = None;
    for rows in [1100, 1101] {
        let page = EntityQuery::<VarcharRow>::new()
            .with_max_limit(5000)
            .fetch_authorized_keyset_connection(db, None, None, window(1100, false, after))
            .await
            .unwrap();
        assert_eq!(page.edges.len(), rows.min(1100));
        after = page.page_info.end_cursor;
    }
    let large = db.clone().with_authorized_scan_config(scan_config(1100));
    assert_eq!(
        walk_scan::<VarcharRow>(&large, 100, |row| row.id.clone())
            .await
            .len(),
        2201
    );
    owned.finish();
}

#[test]
fn a_cursor_returns_every_float_exactly() {
    let mut bits = 0x9e37_79b9_7f4a_7c15_u64;
    let random = (0..20_000).map(|_| {
        bits ^= bits << 13;
        bits ^= bits >> 7;
        bits ^= bits << 17;
        f64::from_bits(bits)
    });
    let limits = [
        0.0,
        -0.0,
        f64::MAX,
        5e-324,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ];
    for value in limits
        .into_iter()
        .chain(random.filter(|value| !value.is_nan()))
    {
        let cursor = encode_keyset_cursor("order", vec![KeysetValue::Float(value)]);
        let read = decode_keyset_cursor(&cursor, "order", 1).unwrap();
        assert_eq!(read, [KeysetValue::Float(value)]);
    }
    let cursor = encode_keyset_cursor("order", vec![KeysetValue::Float(f64::NAN)]);
    let read = decode_keyset_cursor(&cursor, "order", 1).unwrap();
    assert!(matches!(read[..], [KeysetValue::Float(value)] if value.is_nan()));
}

/// A cursor over stored values in the canonical form is the one 0.328.0 issued, so
/// cursors of both versions continue each other's listings.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a disposable database container"
)]
async fn cursors_of_canonical_rows_are_unchanged() {
    fn value(value: &KeysetValue) -> String {
        match value {
            KeysetValue::Float(value) => format!(r#"{{"t":"Float","v":{value:?}}}"#),
            KeysetValue::String(value) => format!(r#"{{"t":"String","v":"{value}"}}"#),
            KeysetValue::Uuid(value) => format!(r#"{{"t":"Uuid","v":"{value}"}}"#),
            other => panic!("{other:?}"),
        }
    }
    fn envelope(cursor: &str) -> String {
        let hex = cursor.strip_prefix("gomk1.").unwrap();
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        String::from_utf8(bytes).unwrap()
    }
    macro_rules! assert_canonical {
        ($db:expr, $entity:ty) => {{
            let page = EntityQuery::<$entity>::new()
                .fetch_authorized_keyset_connection($db, None, None, window(50, false, None))
                .await
                .unwrap();
            assert!(!page.edges.is_empty());
            for edge in page.edges {
                let values: Vec<String> = edge.node.keyset_values().iter().map(value).collect();
                let values = format!(r#""values":[{}]"#, values.join(","));
                let envelope = envelope(&edge.cursor);
                assert!(envelope.contains(&values), "{envelope}: {values}");
            }
        }};
    }
    let owned = Owned::start().await;
    let db = &owned.db;
    let (float, uuid) = if cfg!(feature = "sqlite") {
        ("REAL", "TEXT")
    } else if cfg!(feature = "postgres") {
        ("FLOAT8", "UUID")
    } else {
        ("FLOAT", "UNIQUEIDENTIFIER")
    };
    create(
        db,
        "num_rows",
        &format!("n {float} NOT NULL"),
        &["0.1", "-0.5", "100.07"],
    )
    .await;
    assert_canonical!(db, DoubleRow);
    let text = ["1, 'x'", "1, 'X '"];
    create(
        db,
        "text_rows",
        "scope BIGINT NOT NULL, label VARCHAR(10) NOT NULL",
        &text,
    )
    .await;
    assert_canonical!(db, TextRow);
    execute(
        db,
        &format!(
            "CREATE TABLE uuid_rows (id {uuid} NOT NULL PRIMARY KEY, rank BIGINT NOT NULL);
             INSERT INTO uuid_rows VALUES ('00000000-0000-4000-8000-00000000000a', 1)"
        ),
    )
    .await;
    assert_canonical!(db, UuidRow);
    owned.finish();
}

/// A connection cursor is readable, so it must not carry text that a read transform
/// hides. The page is returned, and only continuing from it is refused. A scan
/// continuation is encrypted and goes on.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a disposable database container"
)]
async fn a_cursor_never_shows_what_a_read_transform_hides() {
    let owned = Owned::start().await;
    let db = &owned.db;
    let text = ["1, 'secret-1'", "1, 'secret-2'", "1, 'secret-3'"];
    create(
        db,
        "text_rows",
        "scope BIGINT NOT NULL, label VARCHAR(10) NOT NULL",
        &text,
    )
    .await;
    let page = |input| {
        EntityQuery::<MaskedRow>::new().fetch_authorized_keyset_connection(db, None, None, input)
    };
    let all = page(window(3, false, None)).await.unwrap();
    assert_eq!(all.edges.len(), 3);
    assert!(!all.page_info.has_next_page);
    let hidden: String = "ecret".bytes().map(|byte| format!("{byte:02x}")).collect();
    for edge in all.edges {
        assert_eq!(edge.node.label, "s...");
        assert!(!edge.cursor.contains(&hidden), "{}", edge.cursor);
        for backward in [false, true] {
            let error = page(window(1, backward, Some(edge.cursor.clone())))
                .await
                .err();
            let error = message(error.unwrap());
            assert!(error.contains("CURSOR_INVALID"), "{error}");
        }
    }
    let seen = walk_scan::<MaskedRow>(db, 1, |row| row.id.clone()).await;
    assert_eq!(seen, ["r0", "r1", "r2"]);

    // Other case and padding hide nothing, and the stored text is the exact position.
    let text = ["1, 'Alpha'", "1, 'beta   '", "1, 'Gamma'", "1, 'gamma'"];
    let column = "scope BIGINT NOT NULL, label CHAR(10) NOT NULL";
    create(db, "text_rows", column, &text).await;
    assert_pages!(db, TidiedRow, TidiedRowWhereInput, 4, "tidied text");
    owned.finish();
}

struct Visibility(fn() -> ReadVisibility);
impl RowPolicy for Visibility {
    fn read_visibility<'a>(
        &'a self,
        _: Option<&'a graphql_orm::async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<
        'a,
        graphql_orm::async_graphql::Result<ReadVisibility>,
    > {
        Box::pin(async { Ok(self.0()) })
    }
    fn can_read_row<'a>(
        &'a self,
        _: Option<&'a graphql_orm::async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, graphql_orm::async_graphql::Result<bool>> {
        let hidden = row
            .downcast_ref::<RankedRow>()
            .is_some_and(|row| row.rank == 0);
        Box::pin(async move { Ok(!hidden) })
    }
    fn can_write_row<'a>(
        &'a self,
        _: Option<&'a graphql_orm::async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        _: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, graphql_orm::async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

/// A row the caller may not see neither ends a scan nor shows up in its
/// continuation, whatever form it is stored in.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_hidden_row_does_not_affect_a_scan() {
    let owned = Owned::start().await;
    execute(
        &owned.db,
        "CREATE TABLE uuid_rows (id TEXT NOT NULL PRIMARY KEY, rank INTEGER NOT NULL);
         INSERT INTO uuid_rows VALUES
             ('00000000-0000-4000-8000-00000000000a', 1),
             ('10000000-0000-4000-8000-0000000000AB', 0),
             ('1000000000004000800000000000EEEE', 0)",
    )
    .await;
    let mut db = owned.db.clone();
    db.set_row_policy(Visibility(|| ReadVisibility::CallbackOnly));
    // One row per batch and per page, so that every row is a position once.
    let db = db.with_authorized_scan_config(AuthorizedScanConfig::new([7; 32], 1, 1));
    let mut seen = Vec::new();
    let mut after = None;
    loop {
        let input = AuthorizedScanInput {
            limit: Some(1),
            after,
            ..Default::default()
        };
        let page = EntityQuery::<RankedRow>::new()
            .fetch_authorized_scan(&db, None, None, input)
            .await
            .unwrap();
        seen.extend(page.nodes.into_iter().map(|row| row.id.to_string()));
        after = page.page_info.continuation;
        let Some(token) = &after else { break };
        let hex: String = "EEEE".bytes().map(|byte| format!("{byte:02x}")).collect();
        assert!(!token.contains("EEEE") && !token.contains(&hex), "{token}");
        assert!(seen.len() <= 3);
    }
    assert_eq!(seen, ["00000000-0000-4000-8000-00000000000a"]);
    owned.finish();
}

/// A handwritten entity, which has no column metadata.
macro_rules! handwritten {
    ($name:ident { $($field:ident: $ty:ty = $source:expr),+ }, $table:literal, $columns:expr, $order:expr, $values:expr, $derived:expr) => {
        #[derive(Clone, Debug)]
        struct $name { $($field: $ty),+ }
        impl DatabaseEntity for $name {
            const TABLE_NAME: &'static str = $table;
            const PLURAL_NAME: &'static str = "HandwrittenRows";
            const PRIMARY_KEY: &'static str = "id";
            const DEFAULT_SORT: &'static str = "id ASC";
            fn column_names() -> &'static [&'static str] {
                &$columns
            }
        }
        impl DatabaseSearchSchema for $name {}
        impl DatabaseSchema for $name {
            fn columns() -> &'static [ColumnDef] {
                &[]
            }
            fn indexes() -> &'static [IndexDef] {
                &[]
            }
            fn composite_unique_indexes() -> &'static [&'static [&'static str]] {
                &[]
            }
        }
        impl EntityRelations for $name {
            fn relation_metadata() -> &'static [RelationMetadata] {
                &[]
            }
        }
        impl Entity for $name {
            fn entity_name() -> &'static str {
                stringify!($name)
            }
            fn metadata() -> &'static EntityMetadata {
                TextRow::metadata()
            }
            fn repository_field_policies() -> &'static [RepositoryFieldPolicyDef] {
                &[]
            }
        }
        impl FromSqlRow<DefaultBackend> for $name {
            fn from_row(row: &<DefaultBackend as OrmBackend>::Row) -> graphql_orm::Result<Self> {
                #[cfg(not(feature = "_mssql"))]
                use graphql_orm::sqlx::Row;
                Ok(Self { $($field: $source(row)?),+ })
            }
        }
        impl AuthorizedKeysetEntity for $name {
            const KEYSET_ORDER: &'static [KeysetOrderColumn] = &[
                KeysetOrderColumn::asc($order).not_null(),
                KeysetOrderColumn::asc("id").not_null(),
            ];
            const KEYSET_FINGERPRINT: &'static str = $table;
            const KEYSET_CURSOR_FIELDS: &'static [KeysetCursorField] = &[
                KeysetCursorField {
                    column: $order,
                    api_name: "label",
                    read_policy: None,
                    graphql_readable: true,
                },
                KeysetCursorField {
                    column: "id",
                    api_name: "id",
                    read_policy: None,
                    graphql_readable: true,
                },
            ];
            fn keyset_values(&self) -> Vec<KeysetValue> {
                $values(self)
            }
            fn render_derived_keyset_column(
                _: DatabaseBackend,
                column: &str,
                _: Option<graphql_orm::graphql::orm::PolicyClock>,
            ) -> graphql_orm::async_graphql::Result<Option<(String, Vec<SqlValue>, bool)>> {
                let derived: Option<&str> = $derived;
                Ok(derived
                    .filter(|_| column == $order)
                    .map(|sql| (sql.to_string(), Vec::new(), false)))
            }
        }
    };
}

/// A result column that shares its name with the order column but holds something
/// else is not the stored order value.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a disposable database container"
)]
async fn result_columns_that_only_share_the_name_are_not_used() {
    type Source = <DefaultBackend as OrmBackend>::Row;
    handwritten!(
        AliasedRow {
            id: String = |row: &Source| row.try_get("id"),
            label: String = |row: &Source| row.try_get("actual")
        },
        "text_rows",
        ["id", "UPPER(label) AS label", "label AS actual"],
        "text_rows.label",
        |row: &Self| vec![
            KeysetValue::String(row.label.clone()),
            KeysetValue::String(row.id.clone()),
        ],
        None
    );
    handwritten!(
        ComputedRow {
            id: String = |row: &Source| row.try_get("id"),
            n: i64 = |row: &Source| row.try_get("n")
        },
        "num_rows",
        ["id", "n"],
        "n",
        |row: &Self| vec![
            KeysetValue::Int(row.n * 10),
            KeysetValue::String(row.id.clone())
        ],
        Some("(n * 10)")
    );
    let owned = Owned::start().await;
    let db = &owned.db;
    let text = ["1, 'a'", "1, 'b'", "1, 'c'"];
    create(
        db,
        "text_rows",
        "scope BIGINT NOT NULL, label VARCHAR(10) NOT NULL",
        &text,
    )
    .await;
    create(db, "num_rows", "n BIGINT NOT NULL", &["1", "2", "3"]).await;
    macro_rules! assert_walks {
        ($entity:ty) => {
            for backward in [false, true] {
                let pool = async |input| {
                    EntityQuery::<$entity>::new()
                        .fetch_authorized_keyset_connection(db, None, None, input)
                        .await
                        .map_err(message)
                };
                let seen = walk(1, backward, pool, |row: &$entity| row.id.clone()).await;
                assert_eq!(seen.unwrap(), ["r0", "r1", "r2"], "{backward}");
            }
        };
    }
    assert_walks!(AliasedRow);
    assert_walks!(ComputedRow);
    owned.finish();
}

/// SQLite compares the stored integer, which an `f64` cannot always hold.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn integers_read_as_floats_are_compared_as_integers() {
    type Source = graphql_orm::sqlx::sqlite::SqliteRow;
    handwritten!(
        IntegerAsFloat {
            id: String = |row: &Source| row.try_get("id"),
            n: f64 = |row: &Source| row.try_get_unchecked("n")
        },
        "num_rows",
        ["id", "n"],
        "n",
        |row: &Self| vec![
            KeysetValue::Float(row.n),
            KeysetValue::String(row.id.clone()),
        ],
        None
    );
    let owned = Owned::start().await;
    let db = &owned.db;
    let numbers = ["1", "1.5", "9007199254740992", "9007199254740993"];
    create(db, "num_rows", "n NUMERIC NOT NULL", &numbers).await;
    for backward in [false, true] {
        let pool = async |input| {
            EntityQuery::<IntegerAsFloat>::new()
                .fetch_authorized_keyset_connection(db, None, None, input)
                .await
                .map_err(message)
        };
        let seen = walk(1, backward, pool, |row: &IntegerAsFloat| row.id.clone()).await;
        assert_eq!(seen.unwrap(), ["r0", "r1", "r2", "r3"], "{backward}");
    }
    owned.finish();
}

/// PostgreSQL infers the type of a text cursor value from the column, and would read
/// the bytes of a text cursor as a `BIGINT`. Without metadata only the result column
/// tells, so the page is returned and continuing from it is refused.
#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "requires a disposable database container"]
async fn a_text_cursor_over_a_number_is_refused() {
    type Source = graphql_orm::sqlx::postgres::PgRow;
    handwritten!(
        NumberAsText {
            id: String = |row: &Source| row.try_get("id"),
            n: i64 = |row: &Source| row.try_get("n")
        },
        "num_rows",
        ["id", "n"],
        "n",
        |row: &Self| vec![
            KeysetValue::String(row.n.to_string()),
            KeysetValue::String(row.id.clone()),
        ],
        None
    );
    let owned = Owned::start().await;
    // Eight digits: as many bytes as a BIGINT has.
    let numbers = ["10000001", "10000002", "10000003"];
    create(&owned.db, "num_rows", "n BIGINT NOT NULL", &numbers).await;
    let page = |input| {
        EntityQuery::<NumberAsText>::new()
            .fetch_authorized_keyset_connection(&owned.db, None, None, input)
    };
    assert_eq!(page(window(3, false, None)).await.unwrap().edges.len(), 3);
    for backward in [false, true] {
        let first = page(window(1, backward, None)).await.unwrap();
        let cursor = first.edges[0].cursor.clone();
        let error = message(page(window(1, backward, Some(cursor))).await.err().unwrap());
        assert!(error.contains("CURSOR_INVALID"), "{error}");
    }
    owned.finish();
}

/// A connection cursor is not a secret and can be forged. It only moves the position.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a disposable database container"
)]
async fn a_forged_cursor_never_reaches_hidden_rows() {
    struct DenyLabel;
    impl FieldPolicy for DenyLabel {
        fn can_read_field<'a>(
            &'a self,
            _: &'a graphql_orm::async_graphql::Context<'_>,
            _: &'a Database,
            _: &'static str,
            field: &'static str,
            _: Option<&'static str>,
            _: Option<&'a (dyn std::any::Any + Send + Sync)>,
        ) -> graphql_orm::futures::future::BoxFuture<'a, graphql_orm::async_graphql::Result<bool>>
        {
            Box::pin(async move { Ok(field != "label") })
        }
        fn can_write_field<'a>(
            &'a self,
            _: &'a graphql_orm::async_graphql::Context<'_>,
            _: &'a Database,
            _: &'static str,
            _: &'static str,
            _: Option<&'static str>,
            _: Option<&'a (dyn std::any::Any + Send + Sync)>,
            _: Option<&'a (dyn std::any::Any + Send + Sync)>,
        ) -> graphql_orm::futures::future::BoxFuture<'a, graphql_orm::async_graphql::Result<bool>>
        {
            Box::pin(async { Ok(false) })
        }
        fn can_read_repository_field<'a>(
            &'a self,
            _: Option<AccessContext<'a>>,
            _: &'a Database,
            _: &'static str,
            field: &'static str,
            _: Option<&'static str>,
            _: Option<&'a (dyn std::any::Any + Send + Sync)>,
        ) -> graphql_orm::futures::future::BoxFuture<'a, graphql_orm::async_graphql::Result<bool>>
        {
            Box::pin(async move { Ok(field != "label") })
        }
    }
    fn scope_one() -> ReadVisibility {
        let filter = TextRowWhereInput {
            scope: Some(IntFilter {
                eq: Some(1),
                ..Default::default()
            }),
            ..Default::default()
        };
        ReadVisibility::Complete(ReadPredicate::from_filter::<DefaultBackend, _>(&filter).unwrap())
    }

    let owned = Owned::start().await;
    let mut db = owned.db.clone();
    db.set_row_policy(Visibility(scope_one));
    let text = ["1, 'a'", "2, 'hidden'", "1, 'z'"];
    let column = "scope BIGINT NOT NULL, label CHAR(8) NOT NULL";
    create(&db, "text_rows", column, &text).await;
    let page = async |db: &Database, input| {
        EntityQuery::<TextRow>::new()
            .fetch_authorized_keyset_connection(db, None, None, input)
            .await
    };
    let cursor = page(&db, window(1, false, None))
        .await
        .unwrap()
        .edges
        .remove(0)
        .cursor;
    let bytes: Vec<u8> = cursor.as_bytes()["gomk1.".len()..]
        .chunks(2)
        .map(|byte| u8::from_str_radix(std::str::from_utf8(byte).unwrap(), 16).unwrap())
        .collect();
    let envelope: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let order = envelope["order"].as_str().unwrap();
    for label in [
        KeysetValue::String("hidden  ".into()),
        KeysetValue::String("HIDDEN".into()),
        KeysetValue::String("é' OR 1=1 --".into()),
        KeysetValue::String("x".repeat(9000)),
        KeysetValue::String("nul\0".into()),
        KeysetValue::Null,
        KeysetValue::Int(5),
        KeysetValue::Float(f64::NAN),
        KeysetValue::Float(f64::INFINITY),
        KeysetValue::Bool(true),
        KeysetValue::Uuid(String::new()),
        KeysetValue::Uuid("00000000-0000-4000-8000-000000000001".into()),
        KeysetValue::Bytes(vec![0xff, 0]),
    ] {
        let forged = encode_keyset_cursor(order, vec![label, KeysetValue::String("r0".into())]);
        for backward in [false, true] {
            if let Ok(page) = page(&db, window(10, backward, Some(forged.clone()))).await {
                assert!(page.edges.iter().all(|edge| edge.node.scope == 1));
            }
        }
    }

    // Nor does a cursor get past the read policy of its order field.
    db.set_field_policy(DenyLabel);
    let error = page(&db, window(10, false, Some(cursor))).await.err();
    assert!(message(error.unwrap()).contains("FORBIDDEN"));
    owned.finish();
}

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<String>>>);
impl ReadQueryObserver for Capture {
    fn on_read(&self, sql: &str, _: usize) {
        self.0.lock().unwrap().push(sql.to_string());
    }
}

/// The plan of a page that continues from `label` and `id`.
#[cfg(not(feature = "_mssql"))]
async fn plan(db: &Database, sql: &str, label: &str, id: &str) -> String {
    use graphql_orm::sqlx::Row;
    let text = |value: &str| {
        if cfg!(feature = "postgres") {
            SqlValue::PgKeysetString(value.to_string())
        } else {
            SqlValue::String(value.to_string())
        }
    };
    let binds = [text(label), text(label), text(label), text(id)];
    if cfg!(feature = "sqlite") {
        let sql = format!("EXPLAIN QUERY PLAN {sql}");
        let rows = DefaultBackend::fetch_rows(db.pool(), &sql, &binds)
            .await
            .unwrap();
        rows.iter()
            .map(|row| row.get::<String, _>("detail"))
            .collect()
    } else {
        let sql = format!("EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) {sql}");
        let rows = DefaultBackend::fetch_rows(db.pool(), &sql, &binds)
            .await
            .unwrap();
        let lines: Vec<String> = rows.iter().map(|row| row.get(0)).collect();
        lines.join("\n")
    }
}

/// The plan SQL Server used.
#[cfg(feature = "_mssql")]
async fn plan(db: &Database, sql: &str, _: &str, _: &str) -> String {
    let rows = DefaultBackend::fetch_rows(
        db.pool(),
        "SELECT CAST(p.query_plan AS NVARCHAR(MAX)) AS plan_xml \
         FROM sys.dm_exec_query_stats s CROSS APPLY sys.dm_exec_sql_text(s.sql_handle) t \
         CROSS APPLY sys.dm_exec_query_plan(s.plan_handle) p \
         WHERE CHARINDEX(@P1, t.text) > 0 ORDER BY s.last_execution_time DESC",
        &[SqlValue::String(sql.to_string())],
    )
    .await
    .unwrap();
    rows[0].try_get("plan_xml").unwrap()
}

fn assert_seeks(plan: &str, index: &str) {
    let seeks = if cfg!(feature = "sqlite") {
        plan.contains(&format!("INDEX {index} (label>"))
            || plan.contains(&format!("INDEX {index} (label<"))
    } else if cfg!(feature = "postgres") {
        // Only the row of the cursor itself is read and left out.
        let left_out = plan.split("Rows Removed by Filter: ").nth(1);
        plan.contains(index)
            && plan.contains("Index Cond")
            && left_out.is_none_or(|rest| rest.lines().next() == Some("1"))
    } else {
        plan.contains("PhysicalOp=\"Index Seek\"") && plan.contains(&format!("Index=\"[{index}]\""))
    };
    let sorts = [
        "TEMP B-TREE",
        "Sort Key",
        "PhysicalOp=\"Sort\"",
        "TopN Sort",
    ];
    assert!(
        seeks && !sorts.iter().any(|sort| plan.contains(sort)),
        "{plan}"
    );
}

macro_rules! assert_page_seeks {
    ($db:expr, $entity:ty, $index:literal, $statements:literal) => {{
        let capture = Capture::default();
        let db = $db.clone().with_read_query_observer(capture.clone());
        let page = |input| {
            EntityQuery::<$entity>::new().fetch_authorized_keyset_connection(&db, None, None, input)
        };
        let first = page(window(100, false, None)).await.unwrap();
        capture.0.lock().unwrap().clear();
        let next = page(window(10, false, first.page_info.end_cursor))
            .await
            .unwrap();
        assert_eq!(next.edges.len(), 10);
        let mut sql = capture.0.lock().unwrap().drain(..).collect::<Vec<_>>();
        assert_eq!(sql.len(), $statements, "{sql:?}");
        sql.retain(|sql| !sql.contains("dm_exec_describe_first_result_set"));
        let [read, probe] = sql.as_slice() else {
            panic!("{sql:?}")
        };
        for (sql, row) in [(read, &first.edges[99].node), (probe, &next.edges[0].node)] {
            assert_seeks(&plan(&db, sql, &row.label, &row.id).await, $index);
        }
    }};
}

/// A continued page seeks its index and reads nothing else for the cursor.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a disposable database container"
)]
async fn continued_pages_seek_their_index() {
    let owned = Owned::start().await;
    let db = &owned.db;
    let labels: Vec<String> = (0..300).map(|i| format!("1, 'label-{i:04}'")).collect();
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let column = if cfg!(feature = "_mssql") {
        "scope BIGINT NOT NULL, label NVARCHAR(40) NOT NULL"
    } else {
        "scope BIGINT NOT NULL, label VARCHAR(40) NOT NULL"
    };
    create(db, "text_rows", column, &labels).await;
    execute(db, "CREATE INDEX text_rows_label ON text_rows (label, id)").await;
    #[cfg(feature = "postgres")]
    execute(db, "ANALYZE text_rows").await;
    assert_page_seeks!(db, TextRow, "text_rows_label", 2);

    // The live collation is looked up for a value outside ASCII only, and once for both.
    #[cfg(feature = "_mssql")]
    for collation in ["SQL_Latin1_General_CP1_CI_AS", "Cyrillic_General_CI_AS"] {
        let column = format!("label VARCHAR(40) COLLATE {collation} NOT NULL");
        let labels: Vec<&str> = labels.iter().map(|label| &label[3..]).collect();
        create(db, "varchar_rows", &column, &labels).await;
        execute(
            db,
            "CREATE INDEX varchar_rows_label ON varchar_rows (label, id)",
        )
        .await;
        assert_page_seeks!(db, VarcharRow, "varchar_rows_label", 2);
        execute(db, "UPDATE varchar_rows SET label = label + NCHAR(8364)").await;
        assert_page_seeks!(db, VarcharRow, "varchar_rows_label", 3);
    }
    owned.finish();
}

/// The cursor and the first row of the page can have their text outside ASCII in
/// different columns.
#[cfg(feature = "_mssql")]
#[tokio::test]
#[ignore = "requires a disposable database container"]
async fn one_read_looks_up_its_collations_once() {
    let owned = Owned::start().await;
    let capture = Capture::default();
    let db = owned.db.clone().with_read_query_observer(capture.clone());
    execute(
        &db,
        "CREATE TABLE varchar_rows (
             id VARCHAR(40) COLLATE SQL_Latin1_General_CP1_CI_AS NOT NULL PRIMARY KEY,
             label VARCHAR(40) COLLATE SQL_Latin1_General_CP1_CI_AS NOT NULL
         );
         INSERT INTO varchar_rows VALUES ('a1', N'café'), (N'é2', N'café'), ('z3', N'café')",
    )
    .await;
    let page = |input| {
        EntityQuery::<VarcharRow>::new().fetch_authorized_keyset_connection(&db, None, None, input)
    };
    let first = page(window(1, false, None)).await.unwrap();
    capture.0.lock().unwrap().clear();
    let next = page(window(1, false, first.page_info.end_cursor))
        .await
        .unwrap();
    assert_eq!(next.edges[0].node.id, "é2");
    let sql = capture.0.lock().unwrap().clone();
    assert_eq!(sql.len(), 3, "{sql:?}");

    // For a query that it cannot describe, the same statement returns a row per error,
    // without a collation. The read refuses such a row.
    let unknown = [SqlValue::String(
        "SELECT label FROM no_such_table".to_string(),
    )];
    let rows = DefaultBackend::fetch_rows(db.pool(), &sql[0], &unknown)
        .await
        .unwrap();
    assert!(!rows.is_empty());
    for row in &rows {
        let collation = row.try_get::<Option<String>, _>("collation").unwrap();
        assert_eq!(collation, None);
    }
    owned.finish();
}

#[cfg(any(feature = "sqlite", feature = "postgres"))]
mod runtime_schema {
    use super::*;
    use graphql_orm::graphql::orm::{
        CollectionId, FieldId, RelationCardinality, RelationId, RelationKeyPair, RuntimeCollection,
        RuntimeField, RuntimeNullPlacement, RuntimeOrderDirection, RuntimeOrderInput,
        RuntimeOrderTerm, RuntimePageRequest, RuntimeQueryLimits, RuntimeRelation,
        RuntimeRelationLimits, RuntimeRelationSelection, RuntimeRelationValue,
        RuntimeScalarOperator, RuntimeSchema, RuntimeValue, RuntimeValueKind,
    };

    fn field(id: &str, value_kind: RuntimeValueKind) -> RuntimeField {
        RuntimeField {
            description: None,
            classification: None,
            export: None,
            id: FieldId::new(id).unwrap(),
            api_name: id.to_string(),
            physical_column: id.to_string(),
            value_kind,
            nullable: false,
            unique: false,
            filterable: true,
            sortable: true,
            generated: false,
            default: None,
            format: None,
            auto_timestamp: None,
            auto_actor: None,
        }
    }

    fn collection(id: &str, key: &str, fields: Vec<RuntimeField>) -> RuntimeCollection {
        RuntimeCollection {
            node_identity: None,
            live_subscriptions: None,
            description: None,
            classification: None,
            id: CollectionId::new(id).unwrap(),
            api_type_name: id.to_string(),
            api_plural_name: format!("{id}s"),
            physical_table: id.to_string(),
            primary_key: vec![FieldId::new(key).unwrap()],
            append_only: false,
            retention_purge: false,
            fields,
            relations: vec![],
            indexes: vec![],
            composite_unique: vec![],
            default_order: vec![RuntimeOrderTerm {
                field: FieldId::new(key).unwrap(),
                direction: RuntimeOrderDirection::Asc,
            }],
            label_fields: vec![],
            search: None,
        }
    }

    /// [`assert_pages`] for `rt_items` ordered by `label`, read directly and as the
    /// to-many relation of its scope.
    async fn assert_runtime_pages(
        db: &Database,
        kind: RuntimeValueKind,
        rows: usize,
        context: &str,
    ) {
        let limits = RuntimeQueryLimits::default();
        let mut scopes = collection(
            "rt_scopes",
            "scope_id",
            vec![field("scope_id", RuntimeValueKind::Integer)],
        );
        scopes.relations.push(RuntimeRelation {
            description: None,
            classification: None,
            export: None,
            id: RelationId::new("scope_items").unwrap(),
            api_name: "scopeItems".to_string(),
            target: CollectionId::new("rt_items").unwrap(),
            key_pairs: vec![RelationKeyPair {
                source: FieldId::new("scope_id").unwrap(),
                target: FieldId::new("scope").unwrap(),
            }],
            cardinality: RelationCardinality::Many,
            enforce_foreign_key: false,
            on_delete: None,
            join: None,
        });
        let items = vec![
            field("id", RuntimeValueKind::String),
            field("scope", RuntimeValueKind::Integer),
            field("label", kind),
        ];
        let schema = RuntimeSchema {
            repository_only: false,
            format_version: 1,
            collections: vec![collection("rt_items", "id", items), scopes],
        }
        .validate()
        .unwrap();
        let items = schema
            .resolve_collection(&CollectionId::new("rt_items").unwrap())
            .unwrap();
        let scopes = schema
            .resolve_collection(&CollectionId::new("rt_scopes").unwrap())
            .unwrap();
        let relation = schema
            .resolve_relation(&scopes, &RelationId::new("scope_items").unwrap())
            .unwrap();
        let item = |name: &str| {
            schema
                .resolve_field(&items, &FieldId::new(name).unwrap())
                .unwrap()
        };
        let id = item("id");
        let projection = schema
            .resolve_projection(&items, std::slice::from_ref(&id))
            .unwrap();
        let scope_id = schema
            .resolve_field(&scopes, &FieldId::new("scope_id").unwrap())
            .unwrap();
        let scope_projection = schema
            .resolve_projection(&scopes, std::slice::from_ref(&scope_id))
            .unwrap();

        for direction in [RuntimeOrderDirection::Asc, RuntimeOrderDirection::Desc] {
            let terms = ["label", "id"].map(|name| RuntimeOrderInput {
                field: item(name),
                direction,
                nulls: RuntimeNullPlacement::Last,
            });
            let order = schema
                .runtime_order(&items, Some(terms.to_vec()), limits)
                .unwrap();
            let fetch = async |size: i64, backward: bool, related: bool, cursor: Option<String>| {
                let page = if backward {
                    RuntimePageRequest::last(size, cursor)
                } else {
                    RuntimePageRequest::first(size, cursor)
                };
                if !related {
                    let request = schema
                        .runtime_read_request(
                            &items,
                            &projection,
                            None,
                            order.clone(),
                            page,
                            false,
                            limits,
                        )
                        .unwrap();
                    return db.execute_runtime_read(&request, None).await.unwrap();
                }
                let only = schema
                    .runtime_compare(
                        &scopes,
                        &scope_id,
                        RuntimeScalarOperator::Eq,
                        RuntimeValue::Integer(1),
                        limits,
                    )
                    .unwrap();
                let parents = schema
                    .runtime_read_request_with_relation_keys(
                        &scopes,
                        &scope_projection,
                        Some(only),
                        schema.runtime_order(&scopes, None, limits).unwrap(),
                        RuntimePageRequest::first(5, None),
                        false,
                        std::slice::from_ref(&relation),
                        limits,
                    )
                    .unwrap();
                let parents = db.execute_runtime_anchored_read(&parents, None).await;
                let request = schema
                    .runtime_relation_batch_request(
                        &relation,
                        parents.unwrap().relation_parents(&relation).unwrap(),
                        &projection,
                        None,
                        order.clone(),
                        RuntimeRelationSelection::ToMany {
                            pages: vec![page],
                            include_count: false,
                        },
                        RuntimeRelationLimits::default(),
                    )
                    .unwrap();
                let mut batch = db
                    .execute_runtime_relation_batch(&request, None)
                    .await
                    .unwrap();
                match batch.results.remove(0).value {
                    RuntimeRelationValue::ToMany(page) => page,
                    other => panic!("{other:?}"),
                }
            };
            let mut expected: Option<Vec<String>> = None;
            for (size, backward, related) in [50, 1, 2]
                .into_iter()
                .flat_map(|size| [false, true].map(|backward| (size, backward)))
                .flat_map(|(size, backward)| [false, true].map(|rel| (size, backward, rel)))
            {
                let mut seen: Vec<String> = Vec::new();
                let mut cursor = None;
                for _ in 0..=rows {
                    let page = fetch(size, backward, related, cursor.take()).await;
                    let ids = page
                        .edges
                        .iter()
                        .map(|edge| edge.node.string(&id).unwrap().to_string());
                    if backward {
                        seen.splice(0..0, ids);
                        cursor = page.page_info.start_cursor;
                        if !page.page_info.has_previous_page {
                            break;
                        }
                    } else {
                        seen.extend(ids);
                        cursor = page.page_info.end_cursor;
                        if !page.page_info.has_next_page {
                            break;
                        }
                    }
                }
                assert_eq!(seen.len(), rows, "{context}: {seen:?}");
                let expected = expected.get_or_insert_with(|| seen.clone());
                assert_eq!(
                    &seen, expected,
                    "{context}, {direction:?}, {size}, {backward}, {related}"
                );
            }
        }
    }

    async fn create_items(db: &Database, ty: &str, values: &[&str]) {
        let values: Vec<String> = values.iter().map(|value| format!("1, {value}")).collect();
        let values: Vec<&str> = values.iter().map(String::as_str).collect();
        let columns = format!("scope BIGINT NOT NULL, label {ty} NOT NULL");
        create(db, "rt_items", &columns, &values).await;
    }

    /// `serde_json` returns the first two with another last digit (#1546).
    const FLOATS: [&str; 4] = [
        "0.0011070000000000001",
        "0.0025830000000000002",
        "-0.5",
        "100.07",
    ];

    async fn create_scopes(db: &Database) {
        let ddl = "CREATE TABLE rt_scopes (scope_id BIGINT NOT NULL PRIMARY KEY);
                   INSERT INTO rt_scopes VALUES (1)";
        execute(db, ddl).await;
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_runtime_pages_rows_in_every_stored_form() {
        use RuntimeValueKind::{Boolean, DateTime, Float, Uuid};
        let owned = Owned::start().await;
        let db = &owned.db;
        create_scopes(db).await;
        for (context, kind, ty, values) in [
            (
                // The form in which typed entities store an `OffsetDateTime`.
                "whole seconds",
                DateTime,
                "TEXT",
                [
                    "'2024-01-01T00:00:00Z'",
                    "'2024-01-01T00:00:01Z'",
                    "'2024-01-01T00:00:02Z'",
                    "'2024-01-01T00:00:02Z'",
                ],
            ),
            (
                "offsets",
                DateTime,
                "TEXT",
                [
                    "'2024-01-01T00:00:00+00:00'",
                    "'2024-01-01T00:00:01+00:00'",
                    "'2024-01-01T00:00:02+00:00'",
                    "'2024-01-01T00:00:02+00:00'",
                ],
            ),
            (
                "mixed precision",
                DateTime,
                "TEXT",
                [
                    "'2024-01-01T00:00:00.100Z'",
                    "'2024-01-01T00:00:01.123000Z'",
                    "'2024-01-01T00:00:02.5Z'",
                    "'2024-01-01T00:00:02Z'",
                ],
            ),
            (
                "upper-case UUIDs",
                Uuid,
                "TEXT",
                [
                    "'0AABCDEF-0000-4000-8000-00000000ABCD'",
                    "'1aabcdef-0000-4000-8000-00000000abcd'",
                    "'2AABCDEF-0000-4000-8000-00000000ABCD'",
                    "'2AABCDEF-0000-4000-8000-00000000ABCD'",
                ],
            ),
            (
                "integers as booleans",
                Boolean,
                "BOOLEAN",
                ["0", "-1", "2", "1"],
            ),
            ("floats", Float, "REAL", FLOATS),
        ] {
            create_items(db, ty, &values).await;
            assert_runtime_pages(db, kind, 4, context).await;
        }
        owned.finish();
    }

    #[cfg(feature = "postgres")]
    #[tokio::test]
    #[ignore = "requires a disposable database container"]
    async fn postgres_runtime_pages_rows_in_every_stored_form() {
        let owned = Owned::start().await;
        let db = &owned.db;
        create_scopes(db).await;
        execute(
            db,
            "CREATE EXTENSION IF NOT EXISTS citext; CREATE DOMAIN short_text AS VARCHAR(8)",
        )
        .await;
        let words = ["'alpha'", "'Alpha'", "'beta'", "'x'", "'x '"];
        for ty in ["TEXT", "VARCHAR(8)", "CHAR(6)", "CITEXT", "short_text"] {
            create_items(db, ty, &words).await;
            assert_runtime_pages(db, RuntimeValueKind::String, 5, ty).await;
        }
        create_items(db, "FLOAT8", &FLOATS).await;
        assert_runtime_pages(db, RuntimeValueKind::Float, 4, "floats").await;
        owned.finish();
    }
}

// ---- MutationQuery::after_primary_key regression tests (#1577 / M4) ----
entity!(IntPkRow, "int_pk_rows", "IntPkRows", "id asc", {
    #[primary_key] #[graphql_orm(auto_generated = false)] #[sortable] id: i64,
    #[sortable] label: String,
});
entity!(FloatPkRow, "float_pk_rows", "FloatPkRows", "id asc", {
    #[primary_key] #[graphql_orm(auto_generated = false)] #[sortable] id: f64,
    #[sortable] label: String,
});
entity!(BoolPkRow, "bool_pk_rows", "BoolPkRows", "id asc", {
    #[primary_key] #[graphql_orm(auto_generated = false)] #[sortable] id: bool,
    #[sortable] label: String,
});
entity!(CompRow, "comp_rows", "CompRows", "a asc, b asc, c asc", {
    #[primary_key] #[graphql_orm(auto_generated = false)] #[filterable(type = "number")] #[sortable] a: i64,
    #[primary_key] #[graphql_orm(auto_generated = false)] #[filterable(type = "string")] #[sortable] b: String,
    #[primary_key] #[graphql_orm(auto_generated = false)] #[filterable(type = "uuid")] #[sortable] c: Uuid,
    #[filterable(type = "number")] #[sortable] v: i64,
});

macro_rules! assert_pk_pages {
    ($db:expr, $entity:ty, $rows:expr, $context:expr, $id:expr, $vals:expr) => {{
        let (db, context, expected_rows) = (&$db, $context, $rows);
        let id = $id;
        let full = db
            .transaction(TransactionMode::StateMachine, |tx| {
                Box::pin(async move {
                    tx.query::<$entity>()
                        .limit(100)
                        .fetch_all()
                        .await
                        .map_err(graphql_orm::graphql::errors::OrmPublicError::from)
                })
            })
            .await
            .unwrap_or_else(|error| panic!("{context} full read: {error:?}"));
        let expected = full.iter().map(id).collect::<Vec<String>>();
        assert_eq!(expected.len(), expected_rows, "{context}");
        for size in [1_i64, 2, 3] {
            let got = db
                .transaction(TransactionMode::StateMachine, |tx| {
                    Box::pin(async move {
                        let mut seen: Vec<String> = Vec::new();
                        let mut last: Option<$entity> = None;
                        for _ in 0..(expected_rows + 5) {
                            let mut q = tx.query::<$entity>().limit(size);
                            if let Some(row) = &last {
                                let vals: Vec<SqlValue> = $vals(row);
                                q = q
                                    .after_primary_key(&vals)
                                    .map_err(graphql_orm::graphql::errors::OrmPublicError::from)?;
                            }
                            let page = q
                                .fetch_all()
                                .await
                                .map_err(graphql_orm::graphql::errors::OrmPublicError::from)?;
                            let done = (page.len() as i64) < size;
                            seen.extend(page.iter().map($id));
                            last = page.last().cloned().or(last);
                            if done {
                                break;
                            }
                        }
                        Ok::<_, graphql_orm::graphql::errors::OrmPublicError>(seen)
                    })
                })
                .await
                .unwrap_or_else(|error| panic!("{context} size={size}: {error:?}"));
            assert_eq!(
                got, expected,
                "after_primary_key must visit every row exactly once in ORDER BY order ({context}, page_size={size})"
            );
        }
    }};
}

/// `MutationQuery::after_primary_key` agrees with `ORDER BY` across integer,
/// UUID, text (mixed case and accents, including PostgreSQL `CITEXT`/`CHAR`/ICU
/// and SQL Server `VARCHAR`/`NVARCHAR` collations), and composite keys on every
/// backend, and refuses unsupported key types with `INVALID_INPUT` (#1577).
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a disposable database container"
)]
async fn mutation_query_after_primary_key_matches_order_by_across_key_types() {
    use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
    use graphql_orm::graphql::filters::IntFilter;

    let owned = Owned::start().await;
    let db = &owned.db;

    // 1. Integer primary key (negative, zero, positive).
    let int_label = if cfg!(feature = "_mssql") {
        "NVARCHAR(40)"
    } else {
        "TEXT"
    };
    execute(
        db,
        &format!(
            "DROP TABLE IF EXISTS int_pk_rows;
             CREATE TABLE int_pk_rows (id BIGINT NOT NULL PRIMARY KEY, label {int_label} NOT NULL);
             INSERT INTO int_pk_rows VALUES (42, 'd'), (-10, 'a'), (0, 'b'), (7, 'c'), (1000, 'e')"
        ),
    )
    .await;
    assert_pk_pages!(
        db,
        IntPkRow,
        5,
        "integer pk",
        |r: &IntPkRow| r.id.to_string(),
        |r: &IntPkRow| vec![SqlValue::Int(r.id)]
    );

    // 2. Text primary keys with mixed case and accents across backend types/collations.
    let n_prefix = if cfg!(feature = "_mssql") { "N" } else { "" };
    let words = [
        "'co-op'",
        "'coop'",
        "'co op'",
        "'cop'",
        "'Coz'",
        "'a_b'",
        "'ab'",
        "'a-c'",
        "'AA'",
        "'b'",
        "'B1'",
        "'Zed'",
        "'apple'",
        &format!("{n_prefix}'café'"),
        &format!("{n_prefix}'Café'"),
        &format!("{n_prefix}'élan'"),
        &format!("{n_prefix}'naïve'"),
        &format!("{n_prefix}'résumé'"),
    ];
    // On case-insensitive collations, 'café' and 'Café' collide in a PRIMARY KEY;
    // keep distinct keys for CI collations while keeping mixed case and accents.
    let ci_words = [
        "'co-op'",
        "'coop'",
        "'co op'",
        "'cop'",
        "'Coz'",
        "'a_b'",
        "'ab'",
        "'a-c'",
        "'AA'",
        "'b'",
        "'B1'",
        "'Zed'",
        "'apple'",
        &format!("{n_prefix}'café'"),
        &format!("{n_prefix}'Élan'"),
        &format!("{n_prefix}'naïve'"),
        &format!("{n_prefix}'Résumé'"),
    ];
    #[cfg(feature = "sqlite")]
    let types: &[(&str, bool)] = &[
        ("TEXT", false),
        ("TEXT COLLATE NOCASE", true),
        ("TEXT COLLATE RTRIM", false),
    ];
    #[cfg(feature = "postgres")]
    let types: &[(&str, bool)] = &[
        ("TEXT", false),
        ("VARCHAR(20)", false),
        ("CHAR(12)", false),
        ("CITEXT", true),
        ("TEXT COLLATE ci", true),
        ("TEXT COLLATE \"C\"", false),
    ];
    #[cfg(feature = "_mssql")]
    let types: &[(&str, bool)] = &[
        ("NVARCHAR(40)", true),
        ("NVARCHAR(40) COLLATE Latin1_General_BIN2", false),
        ("VARCHAR(40) COLLATE SQL_Latin1_General_CP1_CI_AS", true),
        ("VARCHAR(40)", true),
        ("VARCHAR(40) COLLATE Latin1_General_CI_AS", true),
        ("VARCHAR(40) COLLATE Latin1_General_BIN2", false),
    ];
    #[cfg(feature = "postgres")]
    execute(
        db,
        "CREATE EXTENSION IF NOT EXISTS citext; \
         CREATE COLLATION IF NOT EXISTS ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)",
    )
    .await;
    for &(ty, case_insensitive) in types {
        let keys: &[&str] = if case_insensitive { &ci_words } else { &words };
        let rows = keys
            .iter()
            .map(|w| format!("({w}, 1, 'x')"))
            .collect::<Vec<_>>()
            .join(", ");
        let label = if cfg!(feature = "_mssql") {
            "NVARCHAR(40)"
        } else {
            "TEXT"
        };
        execute(
            db,
            &format!(
                "DROP TABLE IF EXISTS text_rows; \
                 CREATE TABLE text_rows (id {ty} NOT NULL PRIMARY KEY, scope BIGINT NOT NULL, label {label} NOT NULL); \
                 INSERT INTO text_rows VALUES {rows}"
            ),
        )
        .await;
        assert_pk_pages!(
            db,
            TextRow,
            keys.len(),
            ty,
            |r: &TextRow| r.id.clone(),
            |r: &TextRow| vec![SqlValue::String(r.id.clone())]
        );
        #[cfg(feature = "_mssql")]
        if ty.starts_with("VARCHAR") {
            let rows = keys
                .iter()
                .map(|w| format!("({w}, 'x')"))
                .collect::<Vec<_>>()
                .join(", ");
            execute(
                db,
                &format!(
                    "DROP TABLE IF EXISTS varchar_rows; \
                     CREATE TABLE varchar_rows (id {ty} NOT NULL PRIMARY KEY, label VARCHAR(40) NOT NULL); \
                     INSERT INTO varchar_rows VALUES {rows}"
                ),
            )
            .await;
            let ctx = format!("declared {ty}");
            assert_pk_pages!(
                db,
                VarcharRow,
                keys.len(),
                &ctx,
                |r: &VarcharRow| r.id.clone(),
                |r: &VarcharRow| vec![SqlValue::String(r.id.clone())]
            );
        }
    }

    // 3. UUID primary key.
    let uuid_ty = if cfg!(feature = "sqlite") {
        "TEXT"
    } else if cfg!(feature = "postgres") {
        "UUID"
    } else {
        "UNIQUEIDENTIFIER"
    };
    let uuids = [
        "01000000-0000-4000-8000-0000000000ff",
        "ff000000-0000-4000-8000-000000000001",
        "00000000-0000-4000-8000-ffffffffffff",
        "00000000-ffff-4000-8000-000000000002",
        "12345678-1234-4234-8234-1234567890ab",
        "abcdef00-0000-4000-bfff-000000000001",
        "abcdef00-0000-4fff-8000-000000000001",
    ];
    let rows = uuids
        .iter()
        .enumerate()
        .map(|(i, u)| format!("('{u}', {i})"))
        .collect::<Vec<_>>()
        .join(", ");
    execute(
        db,
        &format!(
            "DROP TABLE IF EXISTS uuid_rows; \
             CREATE TABLE uuid_rows (id {uuid_ty} NOT NULL PRIMARY KEY, rank BIGINT NOT NULL); \
             INSERT INTO uuid_rows VALUES {rows}"
        ),
    )
    .await;
    assert_pk_pages!(
        db,
        UuidRow,
        uuids.len(),
        "uuid",
        |r: &UuidRow| r.id.to_string(),
        |r: &UuidRow| vec![SqlValue::Uuid(r.id)]
    );

    // 4. Composite primary key (integer, text with mixed case and accents, UUID).
    let b_ty = if cfg!(feature = "_mssql") {
        "VARCHAR(40) COLLATE SQL_Latin1_General_CP1_CI_AS"
    } else if cfg!(feature = "postgres") {
        "CITEXT"
    } else {
        "TEXT COLLATE NOCASE"
    };
    let mut rows = Vec::new();
    for a in [2_i64, 1] {
        for b in [
            format!("{n_prefix}'Élan'"),
            "'beta'".to_owned(),
            "'Alpha'".to_owned(),
        ] {
            for (idx, u) in uuids[..2].iter().enumerate() {
                rows.push(format!("({a}, {b}, '{u}', {idx})"));
            }
        }
    }
    execute(
        db,
        &format!(
            "DROP TABLE IF EXISTS comp_rows; \
             CREATE TABLE comp_rows (a BIGINT NOT NULL, b {b_ty} NOT NULL, c {uuid_ty} NOT NULL, v BIGINT NOT NULL, PRIMARY KEY (a, b, c)); \
             INSERT INTO comp_rows VALUES {}",
            rows.join(", ")
        ),
    )
    .await;
    assert_pk_pages!(
        db,
        CompRow,
        12,
        "composite (i64, text, uuid)",
        |r: &CompRow| format!("{}/{}/{}", r.a, r.b, r.c),
        |r: &CompRow| vec![
            SqlValue::Int(r.a),
            SqlValue::String(r.b.clone()),
            SqlValue::Uuid(r.c),
        ]
    );

    // 5. Filter AND composite cursor: OR branches are grouped properly, and count() agrees.
    let (filtered_len, filtered_count) = db
        .transaction(TransactionMode::StateMachine, |tx| {
            Box::pin(async move {
                let filter = CompRowWhereInput {
                    v: Some(IntFilter {
                        eq: Some(1),
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                let cursor = [
                    SqlValue::Int(1),
                    SqlValue::String("Alpha".into()),
                    SqlValue::Uuid(Uuid::nil()),
                ];
                let rows = tx
                    .query::<CompRow>()
                    .filter(filter.clone())
                    .after_primary_key(&cursor)
                    .map_err(OrmPublicError::from)?
                    .limit(100)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                let count = tx
                    .query::<CompRow>()
                    .filter(filter)
                    .after_primary_key(&cursor)
                    .map_err(OrmPublicError::from)?
                    .count()
                    .await
                    .map_err(OrmPublicError::from)?;
                Ok::<_, OrmPublicError>((rows.len(), count))
            })
        })
        .await
        .unwrap();
    assert_eq!(filtered_len, 6);
    assert_eq!(filtered_count, 6);

    // 6. Explicit ordering after after_primary_key fails closed with INVALID_INPUT.
    let order_err = db
        .transaction(TransactionMode::StateMachine, |tx| {
            Box::pin(async move {
                tx.query::<UuidRow>()
                    .after_primary_key(&[SqlValue::Uuid(Uuid::nil())])
                    .map_err(OrmPublicError::from)?
                    .default_order()
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .unwrap_err();
    assert_eq!(order_err.public_error().code, OrmErrorCode::InvalidInput);

    // 7. Unsupported key types and mismatched value variants fail closed with INVALID_INPUT.
    db.transaction(TransactionMode::StateMachine, |tx| {
        Box::pin(async move {
            let float_err = tx
                .query::<FloatPkRow>()
                .after_primary_key(&[SqlValue::Float(1.0)])
                .err()
                .expect("float primary key must be rejected");
            assert_eq!(
                OrmPublicError::from(float_err).code,
                OrmErrorCode::InvalidInput
            );

            let bool_err = tx
                .query::<BoolPkRow>()
                .after_primary_key(&[SqlValue::Bool(false)])
                .err()
                .expect("bool primary key must be rejected");
            assert_eq!(
                OrmPublicError::from(bool_err).code,
                OrmErrorCode::InvalidInput
            );

            let wrong_variant = tx
                .query::<UuidRow>()
                .after_primary_key(&[SqlValue::String(Uuid::nil().to_string())])
                .err()
                .expect("mismatched SqlValue variant must be rejected");
            assert_eq!(
                OrmPublicError::from(wrong_variant).code,
                OrmErrorCode::InvalidInput
            );

            let wrong_int_variant = tx
                .query::<IntPkRow>()
                .after_primary_key(&[SqlValue::String("1".into())])
                .err()
                .expect("string for integer pk must be rejected");
            assert_eq!(
                OrmPublicError::from(wrong_int_variant).code,
                OrmErrorCode::InvalidInput
            );

            let null_err = tx
                .query::<IntPkRow>()
                .after_primary_key(&[SqlValue::IntNull])
                .err()
                .expect("null pk must be rejected");
            assert_eq!(
                OrmPublicError::from(null_err).code,
                OrmErrorCode::InvalidInput
            );

            let arity_err = tx
                .query::<CompRow>()
                .after_primary_key(&[SqlValue::Int(1)])
                .err()
                .expect("short composite key must be rejected");
            assert_eq!(
                OrmPublicError::from(arity_err).code,
                OrmErrorCode::InvalidInput
            );
            Ok::<_, OrmPublicError>(())
        })
    })
    .await
    .unwrap();

    owned.finish();
}
