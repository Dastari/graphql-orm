use graphql_orm::prelude::*;
use graphql_orm::async_graphql::SimpleObject;

#[derive(GraphQLEntity, SimpleObject, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql(complex)]
#[graphql_entity(backend = "sqlite", table = "policy_fields", plural = "PolicyFields")]
struct PolicyField {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    label: String,
    #[graphql_orm(read_policy = "secret.read")]
    secret: String,
}
#[graphql_orm::async_graphql::ComplexObject]
impl PolicyField {}
fn main() {}

#[derive(GraphQLEntity, SimpleObject, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql(complex)]
#[graphql_entity(backend = "sqlite", table = "visible_fields", plural = "VisibleFields")]
struct VisibleField {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql(skip = false)]
    #[graphql_orm(read_policy = "secret.read")]
    secret: String,
}
#[graphql_orm::async_graphql::ComplexObject]
impl VisibleField {}
