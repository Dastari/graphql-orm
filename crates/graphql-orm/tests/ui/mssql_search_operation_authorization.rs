use graphql_orm::prelude::*;

#[derive(GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(table = "articles", backend = "mssql")]
#[graphql_orm(operation_authorization(
    categories = ["search"],
    all_scopes = ["articles:read"]
))]
struct MssqlSearchOpAuth {
    #[primary_key]
    pub id: String,
    pub title: String,
}

fn main() {}
