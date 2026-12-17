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

/// Input-only exclusion keeps ORM getters eligible for full-text search.
#[derive(GraphQLEntity, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
#[graphql_entity(backend = "sqlite", table = "orm_skip_records", plural = "OrmSkipRecords")]
#[graphql_orm(search(index = true))]
struct OrmSkipRecord {
    #[primary_key]
    #[sortable]
    pub id: String,
    #[graphql_orm(skip_input)]
    #[graphql_orm(searchable(weight = "A"))]
    pub title: String,
    #[graphql_orm(skip_input)]
    #[graphql_orm(json)]
    #[graphql_orm(search_json(path = "$.summary", weight = "C"))]
    pub content: Content,
}

/// `SimpleObject` fields with `#[graphql(skip = false)]` remain readable in GraphQL.
#[derive(
    GraphQLEntity, SimpleObject, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[graphql(complex)]
#[graphql_entity(
    backend = "sqlite",
    table = "simple_skip_false_records",
    plural = "SimpleSkipFalseRecords"
)]
#[graphql_orm(search(index = true))]
struct SimpleSkipFalseRecord {
    #[primary_key]
    #[sortable]
    pub id: String,
    #[graphql(skip = false)]
    #[graphql_orm(searchable(weight = "A"))]
    pub title: String,
    #[graphql(skip = false)]
    #[graphql_orm(json)]
    #[graphql_orm(search_json(path = "$.summary", weight = "C"))]
    pub content: Content,
}

#[graphql_orm::async_graphql::ComplexObject]
impl SimpleSkipFalseRecord {}

fn main() {}
