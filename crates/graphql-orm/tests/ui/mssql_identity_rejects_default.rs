use graphql_orm::prelude::*;

#[derive(RepositoryEntity, Clone, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.DefaultItems",
    plural = "DefaultItems",
    schema_policy = "external_writable"
)]
struct DefaultIdentityItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity", default = "1")]
    id: i32,
    label: String,
}

fn main() {}
