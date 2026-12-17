use graphql_orm::prelude::*;

#[derive(RepositoryEntity, Clone, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.TypedItems",
    plural = "TypedItems",
    schema_policy = "external_writable"
)]
struct MismatchedTypeIdentityItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity", mssql_type = "BIGINT")]
    id: i32,
    label: String,
}

fn main() {}
