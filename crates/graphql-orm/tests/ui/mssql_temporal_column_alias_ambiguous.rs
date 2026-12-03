use graphql_orm::prelude::*;

type LegacyStamp = String;

#[derive(RepositoryEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[repository_entity(backend = "mssql", table = "records", schema_policy = "external_writable")]
struct AmbiguousTemporalAlias {
    #[primary_key]
    id: String,
    #[filterable(type = "date")]
    stamp: Option<LegacyStamp>,
}

fn main() {}
