use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "tickets",
    plural = "Tickets",
    mutation_shapes = "update,delete",
    create_acknowledge = true,
)]
struct Ticket {
    #[primary_key]
    #[sortable]
    id: String,
    title: String,
}

fn main() {}
