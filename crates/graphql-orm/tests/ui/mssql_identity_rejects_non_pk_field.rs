use graphql_orm::prelude::*;

#[derive(RepositoryEntity, Clone, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.NonPkItems",
    plural = "NonPkItems",
    schema_policy = "external_writable"
)]
struct NonPkIdentityItem {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    id: i32,
    #[graphql_orm(auto_generated = "mssql_identity")]
    sequence_no: i32,
}

fn main() {}
