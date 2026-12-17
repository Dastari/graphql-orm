use graphql_orm::prelude::*;

#[derive(RepositoryEntity, Clone, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.Items",
    plural = "Items",
    schema_policy = "external_read_only"
)]
struct ReadOnlyIdentityItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity")]
    id: i32,
    label: String,
}

fn main() {}
