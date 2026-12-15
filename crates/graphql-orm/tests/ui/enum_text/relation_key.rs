use graphql_orm::prelude::*;

#[derive(
    graphql_orm::async_graphql::Enum,
    Copy,
    Clone,
    Debug,
    Eq,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
)]
enum Stage {
    Open,
    Done,
}

#[derive(GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(table = "stages", plural = "StageRecords", backend = "sqlite")]
struct StageRecord {
    #[primary_key]
    #[sortable]
    id: String,
}

#[derive(GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(table = "tickets", plural = "Tickets", backend = "sqlite")]
struct Ticket {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(enum_text)]
    stage: Stage,
    #[graphql(skip)]
    #[relation(target = "StageRecord", from = "stage", to = "id")]
    record: Option<StageRecord>,
}

fn main() {}
