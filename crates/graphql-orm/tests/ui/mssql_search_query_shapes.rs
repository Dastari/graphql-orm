use graphql_orm::prelude::*;

#[derive(GraphQLEntity, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(table = "articles", backend = "mssql", query_shapes = "list,search")]
struct MssqlSearchQueryShape {
    #[primary_key]
    pub id: String,
    pub title: String,
}

fn main() {}
