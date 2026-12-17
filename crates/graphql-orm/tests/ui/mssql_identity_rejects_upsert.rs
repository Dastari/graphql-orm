use graphql_orm::prelude::*;

#[derive(RepositoryEntity, Clone, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.UpsertItems",
    plural = "UpsertItems",
    schema_policy = "external_writable",
    upsert = "code"
)]
struct UpsertIdentityItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity")]
    id: i32,
    #[unique]
    code: String,
    label: String,
}

fn main() {}
