use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(table = "records", queries = false, aggregate = true)]
struct Record {
    #[primary_key]
    #[sortable]
    id: String,
    #[sortable]
    amount: i64,
}

fn main() {}
