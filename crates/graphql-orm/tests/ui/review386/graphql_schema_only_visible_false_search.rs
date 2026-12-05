use graphql_orm::async_graphql::SimpleObject;
use graphql_orm::prelude::*;

#[derive(GraphQLEntity, SimpleObject)]
#[graphql_entity(
    backend = "sqlite",
    table = "records",
    plural = "Records",
    schema_only = true
)]
struct Record {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[graphql(visible = false)]
    #[graphql_orm(searchable(weight = "A"))]
    hidden: String,
}

fn main() {}
