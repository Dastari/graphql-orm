use graphql_orm::prelude::*;

#[derive(RepositoryEntity, Clone, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.NullableItems",
    plural = "NullableItems",
    schema_policy = "external_writable"
)]
struct NullableIdentityItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity")]
    id: Option<i32>,
    label: String,
}

fn main() {}
