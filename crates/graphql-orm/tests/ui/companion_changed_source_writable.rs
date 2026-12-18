use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "items",
    plural = "Items",
    schema_policy = "managed",
    subscriptions = true,
    changed_source = "companion"
)]
struct WritableCompanion {
    #[primary_key]
    #[sortable]
    id: String,
}

fn main() {}
