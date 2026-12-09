use graphql_orm::prelude::GraphQLEntity;

#[derive(GraphQLEntity)]
#[graphql_entity(
    table = "records",
    backend = "sqlite",
    default_sort = "id ASC; DROP TABLE records"
)]
struct Record {
    #[primary_key]
    id: String,
}

fn main() {}
