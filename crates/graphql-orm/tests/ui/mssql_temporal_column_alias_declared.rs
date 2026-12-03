use graphql_orm::prelude::*;

type NaiveDateTime = String;

#[derive(RepositoryEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "records",
    schema_policy = "external_writable"
)]
struct DeclaredTemporalColumn {
    #[primary_key]
    id: String,
    #[filterable(type = "date")]
    #[graphql_orm(mssql_type = "DATETIME2(7)")]
    stamp: Option<NaiveDateTime>,
}

fn main() {}
