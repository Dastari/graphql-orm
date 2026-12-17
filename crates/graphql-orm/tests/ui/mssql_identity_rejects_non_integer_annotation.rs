use graphql_orm::prelude::*;

#[derive(RepositoryEntity, Clone, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.NonIntAnnotatedItems",
    plural = "NonIntAnnotatedItems",
    schema_policy = "external_writable"
)]
struct NonIntAnnotatedIdentityItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity", json)]
    id: i32,
    label: String,
}

fn main() {}
