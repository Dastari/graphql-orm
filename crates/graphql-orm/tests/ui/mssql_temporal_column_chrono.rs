use graphql_orm::prelude::*;

use chrono::{NaiveDate, NaiveDateTime};

#[derive(RepositoryEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "records",
    schema_policy = "external_writable"
)]
struct ChronoTemporalFields {
    #[primary_key]
    id: String,
    #[date_field]
    date: NaiveDate,
    #[date_field]
    stamp: Option<NaiveDateTime>,
    #[date_field]
    utc: chrono::DateTime<chrono::Utc>,
    #[date_field]
    offset: chrono::DateTime<chrono::FixedOffset>,
}

fn main() {}
