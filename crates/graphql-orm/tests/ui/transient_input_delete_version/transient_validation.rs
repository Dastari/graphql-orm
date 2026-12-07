use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "items_no_delete",
    plural = "ItemsNoDelete",
    mutation_shapes = "create,update",
    transient_input(type = "String", on = "delete"),
)]
struct ItemNoDelete {
    #[primary_key]
    #[sortable]
    id: String,
    title: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "items_collide_id",
    plural = "ItemsCollideId",
    transient_input(type = "String", on = "delete", name = "id"),
)]
struct ItemCollideId {
    #[primary_key]
    #[sortable]
    id: String,
    title: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "items_collide_ev",
    plural = "ItemsCollideEv",
    transient_input(type = "String", on = "delete", name = "expected_version"),
)]
struct ItemCollideEv {
    #[primary_key]
    #[sortable]
    id: String,
    title: String,
    #[graphql_orm(version = "managed", default = "0")]
    row_version: i64,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "items_nested_child",
    plural = "ItemsNestedChild",
    nested_create_keys = "parent_id",
    transient_input(type = "String", on = "create", name = "reason"),
)]
struct ItemNestedChild {
    #[primary_key]
    #[sortable]
    id: String,
    parent_id: String,
    title: String,
}

fn main() {}
