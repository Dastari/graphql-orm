use graphql_orm::async_graphql::{Context, Guard, SimpleObject};
use graphql_orm::prelude::*;

struct AllowGuard;

impl Guard for AllowGuard {
    async fn check(&self, _: &Context<'_>) -> graphql_orm::async_graphql::Result<()> {
        Ok(())
    }
}

#[derive(GraphQLSchemaEntity, SimpleObject, Default, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "details", plural = "Details")]
#[graphql(guard = "AllowGuard", visible = true, inaccessible, requires_scopes = "details.read")]
#[graphql(directive = graphql_orm::graphql::federation::federation_authenticated::apply())]
#[graphql(cache_control(private), tag = "internal")]
struct Detail {
    #[primary_key]
    detail_id: String,
    #[graphql(visible = false, guard = "AllowGuard", inaccessible, requires_scopes = "details.read")]
    #[graphql(directive = graphql_orm::graphql::federation::federation_authenticated::apply())]
    #[graphql(cache_control(private), tag = "internal", complexity = 5)]
    note: String,
}

#[derive(GraphQLEntity, SimpleObject, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "records", plural = "Records")]
#[graphql(guard = "AllowGuard", visible = true, inaccessible, complex, requires_scopes = "records.read")]
#[graphql(directive = graphql_orm::graphql::federation::federation_authenticated::apply())]
#[graphql(cache_control(private), tag = "internal")]
struct Record {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql(visible = false, guard = "AllowGuard", inaccessible, requires_scopes = "records.read")]
    #[graphql(directive = graphql_orm::graphql::federation::federation_authenticated::apply())]
    #[graphql(cache_control(private), tag = "internal", complexity = 5)]
    value: String,
    #[graphql(flatten)]
    #[relation(target = "Detail", from = "id", to = "detail_id", emit_fk = false)]
    detail: Detail,
}

#[graphql_orm::async_graphql::ComplexObject]
impl Record {}

fn main() {}
