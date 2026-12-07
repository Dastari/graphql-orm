use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(table = "records", queries = false)]
struct Record {
    #[primary_key]
    #[sortable]
    id: String,
}

schema_roots! {
    entities: [Record],
}

fn main() {}
