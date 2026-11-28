use graphql_orm::prelude::GraphQLEntity;

#[derive(GraphQLEntity)]
#[graphql_entity(table = "records", backend = "postgresql")]
struct Record {
    #[primary_key]
    id: String,
}

fn main() {}
