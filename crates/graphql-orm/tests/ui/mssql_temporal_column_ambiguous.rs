use graphql_orm::prelude::*;

#[derive(RepositoryEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[repository_entity(backend = "mssql", table = "records", schema_policy = "external_writable")]
struct AmbiguousTemporalColumn {
    #[primary_key]
    id: String,
    #[filterable(type = "date")]
    stamp: Option<String>,
}

fn main() {}
