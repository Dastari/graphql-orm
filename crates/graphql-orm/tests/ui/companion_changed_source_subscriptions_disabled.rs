use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "items",
    plural = "Items",
    schema_policy = "external_read_only",
    subscriptions = false,
    changed_source = "companion"
)]
struct DisabledSubCompanion {
    #[primary_key]
    #[sortable]
    id: String,
}

fn main() {}
