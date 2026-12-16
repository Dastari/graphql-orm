use graphql_orm::prelude::*;

#[derive(RepositoryEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "sqlite",
    table = "tickets",
    plural = "Tickets",
    create_acknowledge = true,
)]
struct Ticket {
    #[primary_key]
    #[sortable]
    id: String,
    title: String,
}

fn main() {}
