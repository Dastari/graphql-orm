use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(table = "records", queries = false)]
#[graphql_orm(operation_authorization(categories = ["list"], all_scopes = ["records.read"]))]
struct Record {
    #[primary_key]
    #[sortable]
    id: String,
}

fn main() {}
