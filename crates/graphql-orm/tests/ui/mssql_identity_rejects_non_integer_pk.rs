use graphql_orm::prelude::*;

#[derive(RepositoryEntity, Clone, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.StringItems",
    plural = "StringItems",
    schema_policy = "external_writable"
)]
struct StringIdentityItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity")]
    id: String,
    label: String,
}

fn main() {}
