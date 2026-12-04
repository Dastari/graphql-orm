use graphql_orm::prelude::*;
#[derive(GraphQLEntity)]
#[graphql_entity(backend = "sqlite", table = "records", plural = "Records")]
struct Record {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[graphql(skip)]
    #[graphql_orm(searchable(weight = "A"))]
    hidden: String,
}
fn main() {}
