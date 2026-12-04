use graphql_orm::async_graphql::SimpleObject;
use graphql_orm::prelude::*;

#[derive(
    graphql_orm::async_graphql::SimpleObject,
    serde::Serialize,
    serde::Deserialize,
    Clone,
    Debug,
    PartialEq,
)]
struct Content {
    summary: String,
}

#[derive(
    GraphQLEntity, SimpleObject, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[graphql(complex)]
#[graphql_entity(table = "skipped_search_json_records", backend = "sqlite")]
#[graphql_orm(search(index = true))]
struct SkippedSearchJsonRecord {
    #[primary_key]
    #[sortable]
    pub id: String,

    #[graphql(skip)]
    #[graphql_orm(json)]
    #[graphql_orm(search_json(path = "$.summary", weight = "C"))]
    pub content: Content,
}

#[graphql_orm::async_graphql::ComplexObject]
impl SkippedSearchJsonRecord {}

fn main() {}
