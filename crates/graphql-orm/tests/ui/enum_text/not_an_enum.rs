use graphql_orm::prelude::*;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Stage(String);

#[derive(RepositoryEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[repository_entity(table = "tickets", backend = "sqlite")]
struct Ticket {
    #[primary_key]
    id: String,
    #[graphql_orm(enum_text)]
    stage: Stage,
}

#[derive(RepositoryEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[repository_entity(table = "tickets", backend = "sqlite")]
struct TextTicket {
    #[primary_key]
    id: String,
    #[graphql_orm(enum_text)]
    stage: String,
}

fn main() {}
