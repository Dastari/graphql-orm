use graphql_orm::prelude::*;

#[derive(RepositoryEntity, Clone, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "sqlite",
    table = "items",
    plural = "Items",
    schema_policy = "external_writable"
)]
struct SqliteIdentityItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity")]
    id: i32,
    label: String,
}

fn main() {}
