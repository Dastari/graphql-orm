use graphql_orm::prelude::*;

#[derive(GraphQLEntity, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(table = "records", backend = "sqlite")]
struct LegacyFilterableNameValue {
    #[primary_key]
    pub id: String,
    #[filterable = "int"]
    pub count: i32,
}

fn main() {}
