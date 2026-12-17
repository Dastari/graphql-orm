use graphql_orm::prelude::*;

#[derive(GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "records", plural = "Records")]
struct Record {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(private, order = "public")]
    #[sortable]
    secret_rank: i32,
}

fn main() {}
