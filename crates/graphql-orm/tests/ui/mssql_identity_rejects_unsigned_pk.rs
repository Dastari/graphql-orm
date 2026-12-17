use graphql_orm::prelude::*;

#[derive(RepositoryEntity, Clone, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.UnsignedItems",
    plural = "UnsignedItems",
    schema_policy = "external_writable"
)]
struct UnsignedIdentityItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity")]
    id: u32,
    label: String,
}

fn main() {}
