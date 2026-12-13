//! Reading `NULL` from a non-`Option` column must fail with a decode error that
//! names the column on every backend, including SQLite (#1522).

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

use graphql_orm::prelude::*;
use graphql_orm::rust_decimal::Decimal;
use graphql_orm::uuid::Uuid;

#[derive(GraphQLEntity, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "null_decode_rows",
        plural = "NullDecodeRows",
        default_sort = "id asc",
        auth = "none"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "null_decode_rows",
        plural = "NullDecodeRows",
        default_sort = "id asc",
        auth = "none"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "null_decode_rows",
        plural = "NullDecodeRows",
        default_sort = "id asc",
        auth = "none",
        schema_policy = "external_writable"
    )
)]
#[graphql_orm(projection(
    name = "RequiredRowProjection",
    fields = [id, count32, count64, ratio32, ratio64, flag, label, payload, token, amount, metadata, tags],
    private = true
))]
struct RequiredRow {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    count32: i32,
    count64: i64,
    ratio32: f32,
    ratio64: f64,
    flag: bool,
    label: String,
    payload: Vec<u8>,
    token: Uuid,
    #[graphql_orm(decimal(precision = 10, scale = 2))]
    amount: Decimal,
    #[json_field]
    metadata: serde_json::Value,
    #[graphql_orm(db_column = "tags_json")]
    tags: Vec<String>,
}

#[derive(GraphQLEntity, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "null_decode_rows",
        plural = "OptionalDecodeRows",
        default_sort = "id asc",
        auth = "none"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "null_decode_rows",
        plural = "OptionalDecodeRows",
        default_sort = "id asc",
        auth = "none"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "null_decode_rows",
        plural = "OptionalDecodeRows",
        default_sort = "id asc",
        auth = "none",
        schema_policy = "external_writable"
    )
)]
#[graphql_orm(projection(
    name = "OptionalRowProjection",
    fields = [id, count32, count64, ratio32, ratio64, flag, label, payload, token, amount, metadata, tags],
    private = true
))]
struct OptionalRow {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    count32: Option<i32>,
    count64: Option<i64>,
    ratio32: Option<f32>,
    ratio64: Option<f64>,
    flag: Option<bool>,
    label: Option<String>,
    payload: Option<Vec<u8>>,
    token: Option<Uuid>,
    #[graphql_orm(decimal(precision = 10, scale = 2))]
    amount: Option<Decimal>,
    #[json_field]
    metadata: Option<serde_json::Value>,
    #[graphql_orm(db_column = "tags_json")]
    tags: Option<Vec<String>>,
}

struct Owned {
    db: Database,
    #[cfg(feature = "postgres")]
    owner: owned_postgres::OwnedPostgres,
    #[cfg(feature = "_mssql")]
    owner: owned_mssql::OwnedSqlServer,
}

impl Owned {
    async fn start() -> Self {
        #[cfg(feature = "sqlite")]
        return Self {
            db: Database::connect_sqlite("sqlite::memory:").await.unwrap(),
        };
        #[cfg(feature = "postgres")]
        {
            let owner = owned_postgres::OwnedPostgres::start("null-column-decode").unwrap();
            let pool = graphql_orm::sqlx::postgres::PgPoolOptions::new()
                .max_connections(2)
                .connect(&owner.url)
                .await
                .unwrap();
            Self {
                db: Database::new(pool),
                owner,
            }
        }
        #[cfg(feature = "_mssql")]
        {
            let owner = owned_mssql::OwnedSqlServer::start().await.unwrap();
            let pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(
                &owner.connection_string,
            )
            .await
            .unwrap();
            Self {
                db: Database::builder(pool)
                    .schema_policy(SchemaPolicy::ExternalWritable)
                    .build(),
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
    <DefaultBackend as WriteBackend>::execute_with_binds(db.pool(), sql, &[])
        .await
        .unwrap();
}

async fn create_nullable_table(db: &Database) {
    let ddl = if cfg!(feature = "sqlite") {
        "CREATE TABLE null_decode_rows (
            id TEXT NOT NULL PRIMARY KEY,
            count32 INTEGER NULL,
            count64 INTEGER NULL,
            ratio32 REAL NULL,
            ratio64 REAL NULL,
            flag INTEGER NULL,
            label TEXT NULL,
            payload BLOB NULL,
            token TEXT NULL,
            amount INTEGER NULL,
            metadata TEXT NULL,
            tags_json TEXT NULL
        )"
    } else if cfg!(feature = "postgres") {
        "CREATE TABLE null_decode_rows (
            id TEXT NOT NULL PRIMARY KEY,
            count32 INTEGER NULL,
            count64 BIGINT NULL,
            ratio32 REAL NULL,
            ratio64 DOUBLE PRECISION NULL,
            flag BOOLEAN NULL,
            label TEXT NULL,
            payload BYTEA NULL,
            token UUID NULL,
            amount NUMERIC(10, 2) NULL,
            metadata JSONB NULL,
            tags_json TEXT NULL
        )"
    } else {
        "CREATE TABLE null_decode_rows (
            id NVARCHAR(40) NOT NULL PRIMARY KEY,
            count32 INT NULL,
            count64 BIGINT NULL,
            ratio32 REAL NULL,
            ratio64 FLOAT NULL,
            flag BIT NULL,
            label NVARCHAR(100) NULL,
            payload VARBINARY(100) NULL,
            token UNIQUEIDENTIFIER NULL,
            amount DECIMAL(10, 2) NULL,
            metadata NVARCHAR(MAX) NULL,
            tags_json NVARCHAR(MAX) NULL
        )"
    };
    execute(db, ddl).await;
}

async fn insert_valid_row(db: &Database, id: &str) {
    let sql = if cfg!(feature = "sqlite") {
        format!(
            "INSERT INTO null_decode_rows
             (id, count32, count64, ratio32, ratio64, flag, label, payload, token, amount, metadata, tags_json)
             VALUES ('{id}', 7, 9, 1.5, 2.5, 1, 'ok', X'0102', '11111111-1111-1111-1111-111111111111', 1234, '{{\"k\":1}}', '[\"a\"]')"
        )
    } else if cfg!(feature = "postgres") {
        format!(
            "INSERT INTO null_decode_rows
             (id, count32, count64, ratio32, ratio64, flag, label, payload, token, amount, metadata, tags_json)
             VALUES ('{id}', 7, 9, 1.5, 2.5, TRUE, 'ok', E'\\\\x0102', '11111111-1111-1111-1111-111111111111', 12.34, '{{\"k\":1}}'::jsonb, '[\"a\"]')"
        )
    } else {
        format!(
            "INSERT INTO null_decode_rows
             (id, count32, count64, ratio32, ratio64, flag, label, payload, token, amount, metadata, tags_json)
             VALUES ('{id}', 7, 9, 1.5, 2.5, 1, N'ok', 0x0102, '11111111-1111-1111-1111-111111111111', 12.34, N'{{\"k\":1}}', N'[\"a\"]')"
        )
    };
    execute(db, &sql).await;
}

fn assert_decode_error_names_column(err: &graphql_orm::sqlx::Error, column: &str, context: &str) {
    let rendered = format!("{err:?} | {err}");
    match err {
        graphql_orm::sqlx::Error::ColumnDecode { index, .. } => {
            assert!(
                index.trim_matches('"').eq_ignore_ascii_case(column),
                "{context}: expected decode error naming `{column}`, got index `{index}` ({rendered})"
            );
        }
        other => {
            panic!("{context}: expected ColumnDecode naming `{column}`, got {other:?} ({other})")
        }
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a disposable database container"
)]
async fn non_option_columns_fail_with_column_decode_error_on_null() {
    let owned = Owned::start().await;
    let db = &owned.db;
    create_nullable_table(db).await;

    let columns = [
        "count32",
        "count64",
        "ratio32",
        "ratio64",
        "flag",
        "label",
        "payload",
        "token",
        "amount",
        "metadata",
        "tags_json",
    ];

    // Baseline: a fully populated row decodes cleanly in both entity and projection paths.
    insert_valid_row(db, "baseline").await;
    let entity = EntityQuery::<RequiredRow>::new()
        .filter(&RequiredRowWhereInput {
            id: Some(StringFilter {
                eq: Some("baseline".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .fetch_one(db)
        .await
        .expect("baseline entity should decode")
        .expect("baseline entity row");
    assert_eq!(entity.count32, 7);
    assert_eq!(entity.label, "ok");
    let proj = RequiredRowProjection::query(db)
        .filter(RequiredRowWhereInput {
            id: Some(StringFilter {
                eq: Some("baseline".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .fetch_first()
        .await
        .expect("baseline projection should decode")
        .expect("baseline projection row");
    assert_eq!(proj.count64, 9);

    for column in columns {
        let row_id = format!("null_{column}");
        insert_valid_row(db, &row_id).await;
        execute(
            db,
            &format!("UPDATE null_decode_rows SET {column} = NULL WHERE id = '{row_id}'"),
        )
        .await;

        let filter = RequiredRowWhereInput {
            id: Some(StringFilter {
                eq: Some(row_id.clone()),
                ..Default::default()
            }),
            ..Default::default()
        };

        let entity_err = EntityQuery::<RequiredRow>::new()
            .filter(&filter)
            .fetch_one(db)
            .await
            .expect_err(&format!("entity read must fail when `{column}` is NULL"));
        assert_decode_error_names_column(&entity_err, column, &format!("entity `{column}`"));

        let proj_err = RequiredRowProjection::query(db)
            .filter(filter)
            .fetch_first()
            .await
            .expect_err(&format!(
                "projection read must fail when `{column}` is NULL"
            ));
        assert_decode_error_names_column(&proj_err, column, &format!("projection `{column}`"));
    }

    owned.finish();
}

#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a disposable database container"
)]
async fn option_columns_still_decode_null_as_none() {
    let owned = Owned::start().await;
    let db = &owned.db;
    create_nullable_table(db).await;
    execute(
        db,
        "INSERT INTO null_decode_rows
         (id, count32, count64, ratio32, ratio64, flag, label, payload, token, amount, metadata, tags_json)
         VALUES ('all_null', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)",
    )
    .await;

    let filter = OptionalRowWhereInput {
        id: Some(StringFilter {
            eq: Some("all_null".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let row = EntityQuery::<OptionalRow>::new()
        .filter(&filter)
        .fetch_one(db)
        .await
        .expect("Option entity should decode NULL as None")
        .expect("Option entity row");
    assert_eq!(row.id, "all_null");
    assert!(row.count32.is_none());
    assert!(row.count64.is_none());
    assert!(row.ratio32.is_none());
    assert!(row.ratio64.is_none());
    assert!(row.flag.is_none());
    assert!(row.label.is_none());
    assert!(row.payload.is_none());
    assert!(row.token.is_none());
    assert!(row.amount.is_none());
    assert!(row.metadata.is_none());
    assert!(row.tags.is_none());

    let proj = OptionalRowProjection::query(db)
        .filter(filter)
        .fetch_first()
        .await
        .expect("Option projection should decode NULL as None")
        .expect("Option projection row");
    assert!(proj.count32.is_none());
    assert!(proj.label.is_none());
    assert!(proj.tags.is_none());

    owned.finish();
}

#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a disposable database container"
)]
async fn backend_try_get_required_helpers_reject_null() {
    let owned = Owned::start().await;
    let db = &owned.db;
    create_nullable_table(db).await;
    execute(
        db,
        "INSERT INTO null_decode_rows
         (id, count32, count64, ratio32, ratio64, flag, label, payload, token, amount, metadata, tags_json)
         VALUES ('nulls', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)",
    )
    .await;

    let rows = <DefaultBackend as OrmBackend>::fetch_rows(
        db.pool(),
        "SELECT count64, ratio64, label FROM null_decode_rows WHERE id = 'nulls'",
        &[],
    )
    .await
    .unwrap();
    let row = &rows[0];

    let i64_err = <DefaultBackend as OrmBackend>::try_get_i64(row, "count64")
        .expect_err("try_get_i64 must reject NULL");
    assert_decode_error_names_column(&i64_err, "count64", "try_get_i64");

    let f64_err = <DefaultBackend as OrmBackend>::try_get_f64(row, "ratio64")
        .expect_err("try_get_f64 must reject NULL");
    assert_decode_error_names_column(&f64_err, "ratio64", "try_get_f64");

    let str_err = <DefaultBackend as OrmBackend>::try_get_string(row, "label")
        .expect_err("try_get_string must reject NULL");
    assert_decode_error_names_column(&str_err, "label", "try_get_string");

    assert!(
        <DefaultBackend as OrmBackend>::try_get_optional_i64(row, "count64")
            .unwrap()
            .is_none()
    );
    assert!(
        <DefaultBackend as OrmBackend>::try_get_optional_f64(row, "ratio64")
            .unwrap()
            .is_none()
    );
    assert!(
        <DefaultBackend as OrmBackend>::try_get_optional_string(row, "label")
            .unwrap()
            .is_none()
    );

    owned.finish();
}

/// A host scalar that gives `NULL` a meaning of its own cannot be told from one that
/// only passes `NULL` on. `Option<T>` is how such a field accepts `NULL` (#1522).
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_host_scalar_that_accepts_null_needs_an_option() {
    use graphql_orm::sqlx::{self, Sqlite, ValueRef};

    #[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
    struct Level(i64);
    graphql_orm::async_graphql::scalar!(Level);
    impl sqlx::Type<Sqlite> for Level {
        fn type_info() -> sqlx::sqlite::SqliteTypeInfo {
            <i64 as sqlx::Type<Sqlite>>::type_info()
        }
    }
    impl<'r> sqlx::Decode<'r, Sqlite> for Level {
        fn decode(
            value: sqlx::sqlite::SqliteValueRef<'r>,
        ) -> Result<Self, sqlx::error::BoxDynError> {
            if value.is_null() {
                return Ok(Self(-1));
            }
            <i64 as sqlx::Decode<Sqlite>>::decode(value).map(Self)
        }
    }

    #[derive(GraphQLEntity, serde::Serialize, serde::Deserialize, Clone, Debug)]
    #[graphql_entity(backend = "sqlite", table = "levels", plural = "Levels", auth = "none")]
    struct RequiredLevel {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        id: String,
        level: Level,
    }
    #[derive(GraphQLEntity, serde::Serialize, serde::Deserialize, Clone, Debug)]
    #[graphql_entity(
        backend = "sqlite",
        table = "levels",
        plural = "OptionalLevels",
        auth = "none"
    )]
    struct OptionalLevel {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        id: String,
        level: Option<Level>,
    }

    let owned = Owned::start().await;
    let db = &owned.db;
    execute(
        db,
        "CREATE TABLE levels (id TEXT NOT NULL PRIMARY KEY, level INTEGER)",
    )
    .await;
    execute(db, "INSERT INTO levels VALUES ('a', 3), ('b', NULL)").await;
    let error = EntityQuery::<RequiredLevel>::new()
        .fetch_all(db)
        .await
        .unwrap_err();
    assert_decode_error_names_column(&error, "level", "required host scalar");
    let rows = EntityQuery::<OptionalLevel>::new()
        .fetch_all(db)
        .await
        .unwrap();
    let levels: Vec<_> = rows.into_iter().map(|row| row.level).collect();
    assert_eq!(levels, [Some(Level(3)), None]);
    owned.finish();
}
