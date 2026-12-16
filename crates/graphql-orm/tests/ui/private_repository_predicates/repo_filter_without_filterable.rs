use graphql_orm::prelude::*;

#[derive(GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "records", plural = "Records")]
struct Record {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(filter = "repository")]
    source_tag: String,
}

fn main() {}
