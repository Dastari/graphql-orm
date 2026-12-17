use graphql_orm::prelude::*;

#[derive(RepositoryEntity, Clone, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.CompositeItems",
    plural = "CompositeItems",
    schema_policy = "external_writable"
)]
struct CompositeIdentityItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity")]
    id: i32,
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    tenant: i32,
    label: String,
}

fn main() {}
