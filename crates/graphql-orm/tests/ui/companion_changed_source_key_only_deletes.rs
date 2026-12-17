use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "items",
    plural = "Items",
    schema_policy = "external_read_only",
    subscriptions = true,
    key_only_deletes,
    changed_source = "companion"
)]
struct KeyOnlyDeleteCompanion {
    #[primary_key]
    #[sortable]
    id: String,
}

fn main() {}
