use graphql_orm::prelude::*;

#[derive(GraphQLEntity, Clone, Debug)]
#[graphql_entity(table = "records", backend = "sqlite")]
struct Record {
    #[primary_key]
    #[sortable]
    id: String,
    #[db_column = "other.title"]
    title: String,
}

fn main() {}
