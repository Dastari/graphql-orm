use graphql_orm::prelude::*;

#[derive(GraphQLEntity, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(table = "articles", backend = "mssql")]
struct MssqlSearchableField {
    #[primary_key]
    pub id: String,
    #[graphql_orm(searchable(weight = "A"))]
    pub title: String,
}

fn main() {}
