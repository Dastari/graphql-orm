use graphql_orm::prelude::*;

#[derive(GraphQLEntity, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(table = "articles", backend = "mssql")]
struct MssqlSearchJsonField {
    #[primary_key]
    pub id: String,
    #[graphql_orm(json, search_json(path = "$.summary", weight = "C"))]
    pub payload: graphql_orm::serde_json::Value,
}

fn main() {}
