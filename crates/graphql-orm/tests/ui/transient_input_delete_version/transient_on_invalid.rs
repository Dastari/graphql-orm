use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "items_empty",
    plural = "ItemsEmpty",
    transient_input(type = "String", on = ""),
)]
struct ItemEmpty {
    #[primary_key]
    #[sortable]
    id: String,
    title: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "items_unknown",
    plural = "ItemsUnknown",
    transient_input(type = "String", on = "delete_many"),
)]
struct ItemUnknown {
    #[primary_key]
    #[sortable]
    id: String,
    title: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "items_dup",
    plural = "ItemsDup",
    transient_input(type = "String", on = "create, create"),
)]
struct ItemDup {
    #[primary_key]
    #[sortable]
    id: String,
    title: String,
}

fn main() {}
