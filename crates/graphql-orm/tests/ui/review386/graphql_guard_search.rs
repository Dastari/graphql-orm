use graphql_orm::async_graphql::{Context, Guard, Result, SimpleObject};
use graphql_orm::prelude::*;

struct AllowGuard;

impl Guard for AllowGuard {
    async fn check(&self, _: &Context<'_>) -> Result<()> {
        Ok(())
    }
}

#[derive(GraphQLEntity, SimpleObject)]
#[graphql(complex)]
#[graphql_entity(backend = "sqlite", table = "records", plural = "Records")]
struct Record {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[graphql(guard = "AllowGuard")]
    #[graphql_orm(searchable(weight = "A"))]
    hidden: String,
}

#[graphql_orm::async_graphql::ComplexObject]
impl Record {}

fn main() {}
