use graphql_orm::prelude::*;

#[derive(GraphQLEntity, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(table = "labels", backend = "mssql")]
struct MssqlAllowSearchDocumentField {
    #[primary_key]
    pub id: String,
    #[graphql_orm(private, allow_search_document)]
    pub label: String,
}

fn main() {}
