use graphql_orm::prelude::*;

#[derive(RepositoryEntity, Clone, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.VersionItems",
    plural = "VersionItems",
    schema_policy = "external_writable"
)]
struct VersionIdentityItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity", version)]
    id: i64,
    label: String,
}

fn main() {}
