use graphql_orm::prelude::*;

#[derive(RepositoryEntity, Clone, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.RepoMutationItems",
    plural = "RepoMutationItems",
    schema_policy = "external_writable",
    repository_mutations = true
)]
struct RepoMutationIdentityItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity")]
    id: i32,
    label: String,
}

fn main() {}
