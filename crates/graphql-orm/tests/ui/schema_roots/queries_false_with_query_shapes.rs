use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(table = "records", queries = false, query_shapes = "single")]
struct Record {
    #[primary_key]
    #[sortable]
    id: String,
}

fn main() {}
