use graphql_orm::prelude::*;

// Even a disabled skip retains the legacy Changed selection exclusion.
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(table = "tickets", plural = "Tickets", key_only_deletes)]
struct Ticket {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[graphql(skip = false)]
    #[sortable]
    id: String,
    #[sortable]
    label: String,
}

fn main() {}
