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
            text_stamp nvarchar(64) NOT NULL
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

        let upserted = GeneratedTemporalWrite::upsert(
            &database,
            input(language, "2026-06-11", "14:34:56", Some("+01:00")),
        )
        .await?;
        assert_eq!(upserted.action, ChangeAction::Updated);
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

    server.cleanup()?;
    Ok(())
}
