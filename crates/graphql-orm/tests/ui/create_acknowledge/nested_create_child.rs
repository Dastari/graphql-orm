use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "tickets",
    plural = "Tickets",
    nested_create_keys = ["parent_id"],
    create_acknowledge = true,
)]
struct Ticket {
    #[primary_key]
    #[sortable]
    id: String,
    parent_id: String,
    title: String,
}

fn main() {}
