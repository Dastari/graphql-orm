#[graphql_orm::graphql_policy_object]
#[derive(
    graphql_orm::GraphQLEntity,
    graphql_orm::async_graphql::SimpleObject,
)]
#[graphql(complex)]
#[graphql_entity(backend = "sqlite", table = "hidden_fields", plural = "HiddenFields")]
struct HiddenField {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    label: String,
    #[graphql_orm(private)]
    #[graphql(skip = false)]
    secret: String,
}
fn main() {}
