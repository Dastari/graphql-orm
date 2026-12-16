use graphql_orm::prelude::*;

#[derive(GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "records", plural = "Records")]
struct Record {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(private, filter = "public")]
    #[filterable(type = "string")]
    secret_tag: String,
}

fn main() {}
