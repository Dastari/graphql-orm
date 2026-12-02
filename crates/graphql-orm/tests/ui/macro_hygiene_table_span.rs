use graphql_orm::prelude::GraphQLEntity;

#[derive(GraphQLEntity)]
#[graphql_entity(table = "records\0", backend = "sqlite")]
struct Record {
    #[primary_key]
    id: String,
}

fn main() {}
