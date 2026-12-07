use graphql_orm::prelude::*;

#[derive(GraphQLEntity, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(table = "articles", backend = "mssql")]
#[graphql_orm(search(index = true, language = "english"))]
struct MssqlSearchEntity {
    #[primary_key]
    pub id: String,
    pub title: String,
}

fn main() {}
