use graphql_orm::prelude::*;

#[derive(GraphQLEntity)]
#[graphql_entity(backend = "sqlite", table = "articles", plural = "Articles")]
struct Article {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql(skip)]
    #[graphql_orm(searchable(weight = "A"))]
    title: String,
}

#[derive(GraphQLEntity)]
#[graphql_entity(backend = "sqlite", table = "documents", plural = "Documents")]
struct Document {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql(skip_output)]
    #[graphql_orm(json, search_json(path = "$.summary", weight = "C"))]
    content: serde_json::Value,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "items", plural = "Items")]
struct Item {
    #[primary_key]
    #[graphql(skip_output)]
    id: String,
    #[sortable]
    label: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "notes", plural = "Notes")]
struct Note {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql(skip_output)]
    #[graphql_orm(filter = "public")]
    #[filterable(type = "string")]
    #[subscription_filterable]
    content: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "memos", plural = "Memos")]
struct Memo {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql(skip)]
    #[graphql_orm(filter = "public")]
    #[filterable(type = "string")]
    #[subscription_filterable]
    content: String,
}

fn main() {}
