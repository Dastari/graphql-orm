use graphql_orm::prelude::*;

type NaiveDateTime = time::OffsetDateTime;

#[derive(RepositoryEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "records",
    schema_policy = "external_writable"
)]
struct AmbiguousTemporalAlias {
    #[primary_key]
    id: String,
    #[date_field]
    stamp: NaiveDateTime,
}

fn main() {}
