use graphql_orm::async_graphql::{Context, SimpleObject};
use graphql_orm::prelude::*;

fn is_visible(_: &Context<'_>) -> bool {
    true
}

#[derive(GraphQLEntity, SimpleObject)]
#[graphql(complex)]
#[graphql_entity(backend = "sqlite", table = "records", plural = "Records")]
struct Record {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[graphql(visible = "is_visible")]
    #[graphql_orm(searchable(weight = "A"))]
    hidden: String,
}

#[graphql_orm::async_graphql::ComplexObject]
impl Record {}

fn main() {}
