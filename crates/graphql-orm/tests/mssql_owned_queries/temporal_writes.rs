use super::owned_mssql::{OwnedSqlServer, execute_batch};
use graphql_orm::db::mssql::{MssqlPool, MssqlPoolOptions};
use graphql_orm::graphql::filters::DateFilter;
use graphql_orm::graphql::orm::{ChangeAction, DatabaseFilter, SqlValue};
use graphql_orm::prelude::*;

#[derive(RepositoryEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.GeneratedTemporalWrites",
    schema_policy = "external_writable",
    upsert = "id"
)]
struct GeneratedTemporalWrite {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    id: String,
    #[filterable(type = "date")]
    #[graphql_orm(mssql_type = "DATETIME")]
    legacy_stamp: String,
    #[graphql_orm(mssql_type = "DATETIME2(7)")]
    precise_stamp: String,
    #[graphql_orm(mssql_type = "DATETIMEOFFSET(7)")]
    offset_stamp: Option<String>,
    #[graphql_orm(mssql_type = "DATE")]
    calendar_date: String,
    #[graphql_orm(mssql_type = "TIME(7)")]
    clock_time: String,
    #[filterable(type = "date")]
    #[graphql_orm(mssql_type = "NVARCHAR(64)")]
    text_stamp: String,
    #[graphql_orm(mssql_type = "DATETIME2(7)")]
    updated_at: String,
}

async fn assert_stored(
    pool: &MssqlPool,
    id: &str,
    date: &str,
    seconds: &str,
    offset: Option<&str>,
    context: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let rows = pool
        .fetch_rows(
            "SELECT legacy_stamp, precise_stamp, offset_stamp, calendar_date, clock_time, \
             text_stamp FROM dbo.GeneratedTemporalWrites WHERE id = @P1",
            &[SqlValue::String(id.into())],
        )
        .await?;
    assert_eq!(rows.len(), 1, "{context}");
    let row = &rows[0];
    for (column, expected) in [
        ("legacy_stamp", format!("{date}T00:00:00Z")),
        ("precise_stamp", format!("{date}T{seconds}.123456700Z")),
        ("calendar_date", date.to_owned()),
        ("clock_time", format!("{seconds}.123456700")),
        ("text_stamp", format!("{date} {seconds}.123456700 +00:00")),
    ] {
        assert_eq!(
            row.try_get::<String, _>(column)?,
            expected,
            "{context} {column}"
        );
    }
    if !pool.options().get_typed_temporal_parameters() {
        let filter = GeneratedTemporalWriteWhereInput {
            text_stamp: Some(DateFilter {
                eq: Some(format!("{date} {seconds}.123456700 +00:00")),
                ..Default::default()
            }),
            ..Default::default()
        };
        let (filters, mut values) = filter.to_sql_conditions();
        assert!(matches!(&values[..], [SqlValue::Temporal(_)]));
        values.push(SqlValue::String(id.into()));
        let sql = format!(
            "SELECT id FROM dbo.GeneratedTemporalWrites WHERE {} AND id = @P2",
            filters.join(" AND ")
        );
        assert_eq!(
            pool.fetch_rows(&sql, &values).await?.len(),
            1,
            "{context} text filter"
        );
    }
    let expected_offset = offset.map(|offset| format!("{date}T{seconds}.123456700{offset}"));
    assert_eq!(
        row.try_get::<Option<String>, _>("offset_stamp")?,
        expected_offset,
        "{context} offset_stamp"
    );
    Ok(())
}

fn input(
    id: &str,
    date: &str,
    seconds: &str,
    offset: Option<&str>,
) -> CreateGeneratedTemporalWriteInput {
    CreateGeneratedTemporalWriteInput {
        id: id.into(),
        legacy_stamp: date.into(),
        precise_stamp: format!("{date}T{seconds}.1234567"),
        offset_stamp: offset.map(|offset| format!("{date}T{seconds}.1234567{offset}")),
        calendar_date: date.into(),
        clock_time: format!("{seconds}.1234567"),
        text_stamp: format!("{date} {seconds}.123456700 +00:00"),
    }
}

#[tokio::test]
#[ignore = "starts disposable SQL Server"]
async fn generated_temporal_writes_follow_physical_columns()
-> Result<(), Box<dyn std::error::Error>> {
    let mut server = OwnedSqlServer::start().await?;
    execute_batch(
        &server.connection_string,
        "CREATE TABLE dbo.GeneratedTemporalWrites (
            id nvarchar(64) NOT NULL PRIMARY KEY,
            legacy_stamp datetime NOT NULL,
            precise_stamp datetime2(7) NOT NULL,
            offset_stamp datetimeoffset(7) NULL,
            calendar_date date NOT NULL,
            clock_time time(7) NOT NULL,
            text_stamp nvarchar(64) NOT NULL,
            updated_at datetime2(7) NOT NULL DEFAULT '2000-01-01T00:00:00'
        );",
    )
    .await?;

    for (language, parsed_date) in [("British", "2026-09-04"), ("us_english", "2026-04-09")] {
        execute_batch(
            &server.connection_string,
            &format!("ALTER LOGIN [sa] WITH DEFAULT_LANGUAGE = {language};"),
        )
        .await?;
        let pool = MssqlPool::connect_ado_external_writable(&server.connection_string).await?;
        assert!(!pool.options().get_typed_temporal_parameters());
        let session = pool
            .fetch_rows(
                "SELECT @@LANGUAGE AS language, \
             CONVERT(char(10), CONVERT(datetime, '2026-04-09'), 23) AS parsed_date",
                &[],
            )
            .await?;
        assert_eq!(session[0].try_get::<String, _>("language")?, language);
        assert_eq!(session[0].try_get::<String, _>("parsed_date")?, parsed_date);
        let database = Database::<MssqlBackend>::builder(pool.clone())
            .schema_policy(SchemaPolicy::ExternalWritable)
            .build();

        let row = GeneratedTemporalWrite::insert(
            &database,
            input(language, "2026-04-09", "12:34:56", Some("+05:30")),
        )
        .await?;
        assert_stored(
            &pool,
            &row.id,
            "2026-04-09",
            "12:34:56",
            Some("+05:30"),
            &format!("{language} insert"),
        )
        .await?;

        let update = input(language, "2026-05-10", "13:34:56", Some("-03:30"));
        GeneratedTemporalWrite::update_by_id(
            &database,
            &row.id,
            UpdateGeneratedTemporalWriteInput {
                legacy_stamp: Some(update.legacy_stamp),
                precise_stamp: Some(update.precise_stamp),
                offset_stamp: Some(update.offset_stamp),
                calendar_date: Some(update.calendar_date),
                clock_time: Some(update.clock_time),
                text_stamp: Some(update.text_stamp),
            },
        )
        .await?
        .expect("row exists");
        assert_stored(
            &pool,
            &row.id,
            "2026-05-10",
            "13:34:56",
            Some("-03:30"),
            &format!("{language} update"),
        )
        .await?;

        execute_batch(
            &server.connection_string,
            "UPDATE dbo.GeneratedTemporalWrites SET updated_at = '2000-01-01T00:00:00';",
        )
        .await?;
        let upserted = GeneratedTemporalWrite::upsert(
            &database,
            input(language, "2026-06-11", "14:34:56", Some("+01:00")),
        )
        .await?;
        assert_eq!(upserted.action, ChangeAction::Updated);
        let clock = pool
            .fetch_rows(
                "SELECT id FROM dbo.GeneratedTemporalWrites
             WHERE id = @P1 AND updated_at BETWEEN
             DATEADD(second, -30, SYSUTCDATETIME()) AND SYSUTCDATETIME()",
                &[SqlValue::String(row.id.clone())],
            )
            .await?;
        assert_eq!(
            clock.len(),
            1,
            "upsert refreshes the physical datetime2 clock"
        );
        assert_stored(
            &pool,
            &row.id,
            "2026-06-11",
            "14:34:56",
            Some("+01:00"),
            &format!("{language} upsert update"),
        )
        .await?;

        let new_id = format!("{language}-upsert");
        let upserted = GeneratedTemporalWrite::upsert(
            &database,
            input(&new_id, "2026-07-12", "15:34:56", Some("+09:30")),
        )
        .await?;
        assert_eq!(upserted.action, ChangeAction::Created);
        assert_stored(
            &pool,
            &new_id,
            "2026-07-12",
            "15:34:56",
            Some("+09:30"),
            &format!("{language} upsert insert"),
        )
        .await?;
    }
    let pool = MssqlPool::connect_ado_external_writable_with(
        &server.connection_string,
        MssqlPoolOptions::new().typed_temporal_parameters(true),
    )
    .await?;
    let database = Database::<MssqlBackend>::builder(pool.clone())
        .schema_policy(SchemaPolicy::ExternalWritable)
        .build();
    let row = GeneratedTemporalWrite::insert(
        &database,
        input("opt-in", "2026-04-09", "12:34:56", Some("+05:30")),
    )
    .await?;
    assert_stored(
        &pool,
        &row.id,
        "2026-04-09",
        "12:34:56",
        Some("+05:30"),
        "opted-in pool",
    )
    .await?;

    GeneratedTemporalWrite::update_by_id(
        &database,
        &row.id,
        UpdateGeneratedTemporalWriteInput {
            offset_stamp: Some(None),
            ..Default::default()
        },
    )
    .await?
    .expect("row exists");
    assert_stored(
        &pool,
        &row.id,
        "2026-04-09",
        "12:34:56",
        None,
        "clear offset",
    )
    .await?;

    let stamp = "2026-04-09T00:30:00+05:30";
    let mut with_offset = input("local-clock", "2026-04-09", "00:30:00", Some("+05:30"));
    with_offset.legacy_stamp = stamp.into();
    with_offset.precise_stamp = stamp.into();
    with_offset.offset_stamp = Some(stamp.into());
    let row = GeneratedTemporalWrite::insert(&database, with_offset).await?;
    assert_eq!(row.legacy_stamp, "2026-04-09T00:30:00Z");
    assert_eq!(row.precise_stamp, "2026-04-09T00:30:00Z");
    assert_eq!(row.offset_stamp.as_deref(), Some(stamp));

    server.cleanup()?;
    Ok(())
}

#[derive(RepositoryEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.TemporalKeys",
    schema_policy = "external_writable",
    upsert = "id"
)]
struct TemporalKey {
    #[primary_key]
    #[graphql_orm(auto_generated = false, mssql_type = "DATETIME")]
    #[filterable(type = "date")]
    id: String,
    label: String,
    #[graphql_orm(version = "managed", default = "0")]
    version: i64,
}

#[tokio::test]
#[ignore = "starts disposable SQL Server"]
async fn temporal_primary_key_identifies_the_written_row_under_dmy()
-> Result<(), Box<dyn std::error::Error>> {
    let mut server = OwnedSqlServer::start().await?;
    execute_batch(
        &server.connection_string,
        "CREATE TABLE dbo.TemporalKeys (
            id datetime NOT NULL PRIMARY KEY,
            label nvarchar(64) NOT NULL,
            version bigint NOT NULL DEFAULT 0
        );
        ALTER LOGIN [sa] WITH DEFAULT_LANGUAGE = British;",
    )
    .await?;
    let pool = MssqlPool::connect_ado_external_writable(&server.connection_string).await?;
    let database = Database::<MssqlBackend>::builder(pool)
        .schema_policy(SchemaPolicy::ExternalWritable)
        .build();

    let row = TemporalKey::insert(
        &database,
        CreateTemporalKeyInput {
            id: "2026-04-09".into(),
            label: "first".into(),
        },
    )
    .await?;
    assert_eq!(row.id, "2026-04-09T00:00:00Z");

    execute_batch(
        &server.connection_string,
        "INSERT INTO dbo.TemporalKeys (id, label) VALUES (CONVERT(datetime, '20261005', 112), 'decoy');",
    )
    .await?;
    let row = TemporalKey::insert(
        &database,
        CreateTemporalKeyInput {
            id: "2026-05-10".into(),
            label: "second".into(),
        },
    )
    .await?;
    assert_eq!(
        row.label, "second",
        "readback must never return the DMY decoy"
    );
    assert_eq!(row.id, "2026-05-10T00:00:00Z");

    let id = "2026-04-09T00:00:00.002".to_owned();
    let row = TemporalKey::insert(
        &database,
        CreateTemporalKeyInput {
            id: id.clone(),
            label: "created".into(),
        },
    )
    .await?;
    assert_eq!(row.label, "created");
    let row = TemporalKey::update_by_id(
        &database,
        &id,
        UpdateTemporalKeyInput {
            label: Some("updated".into()),
        },
    )
    .await?
    .expect("rounded datetime key exists");
    assert_eq!(row.label, "updated");
    assert_eq!(row.id, "2026-04-09T00:00:00.003Z");

    let outcome = TemporalKey::upsert(
        &database,
        CreateTemporalKeyInput {
            id: id.clone(),
            label: "upserted".into(),
        },
    )
    .await?;
    assert_eq!(outcome.action, ChangeAction::Updated);
    assert_eq!(outcome.entity.label, "upserted");
    assert_eq!(outcome.entity.id, "2026-04-09T00:00:00.003Z");
    let swapped = TemporalKey::compare_and_swap(
        &database,
        &id,
        outcome.entity.version,
        TemporalKeyWhereInput::default(),
        UpdateTemporalKeyInput {
            label: Some("swapped".into()),
        },
    )
    .await?;
    let ConditionalUpdateOutcome::Updated(row) = swapped else {
        panic!("compare-and-swap should match the rounded temporal key");
    };
    assert_eq!(row.version, outcome.entity.version + 1);
    assert_eq!(row.label, "swapped");

    server.cleanup()?;
    Ok(())
}

#[tokio::test]
#[ignore = "starts disposable SQL Server"]
async fn declared_temporal_range_precision_and_local_clock()
-> Result<(), Box<dyn std::error::Error>> {
    let mut server = OwnedSqlServer::start().await?;
    let pool = MssqlPool::connect_ado_external_writable_with(
        &server.connection_string,
        MssqlPoolOptions::new()
            .typed_temporal_parameters(true)
            .query_timeout(Some(std::time::Duration::from_secs(15))),
    )
    .await?;
    let mut failures = Vec::new();
    for (sql_type, input, expected) in [
        (
            "DATETIME",
            "2026-04-09T00:00:00.002",
            "2026-04-09T00:00:00.003Z",
        ),
        (
            "SMALLDATETIME",
            "2026-04-09T00:00:30",
            "2026-04-09T00:01:00Z",
        ),
        (
            "DATETIME2(3)",
            "2026-04-09T00:00:00.1235",
            "2026-04-09T00:00:00.124Z",
        ),
        (
            "DATETIME",
            "2026-04-09T00:30:00+05:30",
            "2026-04-09T00:30:00Z",
        ),
        (
            "DATETIME2(7)",
            "2026-04-09T00:30:00+05:30",
            "2026-04-09T00:30:00Z",
        ),
        (
            "DATETIMEOFFSET(7)",
            "2026-04-09T00:30:00+05:30",
            "2026-04-09T00:30:00+05:30",
        ),
        ("DATETIME", "1753-01-01", "1753-01-01T00:00:00Z"),
        (
            "DATETIME",
            "1752-12-31T23:59:59.9999999",
            "1753-01-01T00:00:00Z",
        ),
        (
            "DATETIME",
            "9999-12-31T23:59:59.997",
            "9999-12-31T23:59:59.997Z",
        ),
        ("SMALLDATETIME", "1900-01-01", "1900-01-01T00:00:00Z"),
        (
            "SMALLDATETIME",
            "1899-12-31T23:59:59",
            "1900-01-01T00:00:00Z",
        ),
        (
            "SMALLDATETIME",
            "2079-06-06T23:59:29",
            "2079-06-06T23:59:00Z",
        ),
        ("DATETIME2", "1752-12-31", "1752-12-31T00:00:00Z"),
    ] {
        let value = SqlValue::String(input.into()).with_mssql_write_type(sql_type);
        match pool.fetch_rows("SELECT @P1 AS stamp", &[value]).await {
            Ok(rows) => {
                let actual = rows[0].try_get::<String, _>("stamp")?;
                if actual != expected {
                    failures.push(format!(
                        "{sql_type} {input}: expected {expected}, got {actual}"
                    ));
                }
            }
            Err(error) => failures.push(format!("{sql_type} {input}: {error}")),
        }
    }

    for (sql_type, input) in [
        ("DATETIME", "1752-12-31T12:00:00"),
        ("DATETIME", "9999-12-31T23:59:59.999"),
        ("SMALLDATETIME", "1899-12-31T23:59:29"),
        ("SMALLDATETIME", "2079-06-06T23:59:30"),
        ("SMALLDATETIME", "2079-06-07T00:00:00"),
        ("SMALLDATETIME", "2080-01-01T00:00:00"),
    ] {
        let value = SqlValue::String(input.into()).with_mssql_write_type(sql_type);
        match pool.fetch_rows("SELECT @P1 AS stamp", &[value]).await {
            Err(graphql_orm::sqlx::Error::Encode(_)) => {}
            Err(error) => failures.push(format!(
                "{sql_type} {input}: expected encode error, got {error}"
            )),
            Ok(_) => failures.push(format!("{sql_type} accepted out-of-range input {input}")),
        }
    }

    server.cleanup()?;
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

mod nested {
    use super::*;

    #[derive(
        GraphQLEntity,
        GraphQLOperations,
        GraphQLRelations,
        graphql_orm::async_graphql::SimpleObject,
        Clone,
        Debug,
        serde::Serialize,
        serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "mssql",
        table = "TemporalParents",
        schema_policy = "external_writable"
    )]
    #[graphql(complex)]
    struct TemporalParent {
        #[primary_key]
        #[sortable]
        #[graphql_orm(auto_generated = false, mssql_type = "DATETIME")]
        id: String,
        #[relation(
            target = "TemporalChild",
            from = "id",
            to = "parent_id",
            multiple,
            nested_create
        )]
        #[graphql(skip)]
        #[serde(default)]
        children: Vec<TemporalChild>,
    }

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "mssql",
        table = "TemporalChildren",
        schema_policy = "external_writable",
        nested_create_keys = ["parent_id"]
    )]
    struct TemporalChild {
        #[primary_key]
        #[sortable]
        #[graphql_orm(auto_generated = false)]
        id: String,
        #[graphql_orm(mssql_type = "DATETIME")]
        parent_id: String,
    }

    schema_roots! {
        backend: "mssql", schema_policy: "external_writable",
        query_custom_ops: [], entities: [TemporalParent, TemporalChild],
    }

    #[tokio::test]
    #[ignore = "starts disposable SQL Server"]
    async fn temporal_writes_nested_bindings_match_stored_precision()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut server = OwnedSqlServer::start().await?;
        execute_batch(
            &server.connection_string,
            "CREATE TABLE TemporalParents (id datetime NOT NULL PRIMARY KEY);
             CREATE TABLE TemporalChildren (
                 id nvarchar(64) NOT NULL PRIMARY KEY,
                 parent_id datetime NOT NULL REFERENCES TemporalParents(id)
             );",
        )
        .await?;
        let pool = MssqlPool::connect_ado_external_writable(&server.connection_string).await?;
        let database = Database::<MssqlBackend>::builder(pool.clone())
            .schema_policy(SchemaPolicy::ExternalWritable)
            .build();
        let response = schema_builder(database)
            .finish()
            .execute(
                graphql_orm::async_graphql::Request::new(
                    r#"mutation {
                        createTemporalParent(input: {
                            id: "2026-04-09T00:00:00.002", children: [{ id: "child" }]
                        }) {
                            success temporalParent { id }
                        }
                    }"#,
                )
                .data(AuthSubject::new("temporal-nested-create")),
            )
            .await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        let data = response.data.into_json()?;
        assert_eq!(data["createTemporalParent"]["success"], true, "{data}");
        let rows = pool
            .fetch_rows(
                "SELECT parent.id FROM TemporalParents AS parent
                 JOIN TemporalChildren AS child ON child.parent_id = parent.id
                 WHERE child.id = 'child'",
                &[],
            )
            .await?;
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].try_get::<String, _>("id")?,
            "2026-04-09T00:00:00.003Z"
        );
        server.cleanup()?;
        Ok(())
    }
}
