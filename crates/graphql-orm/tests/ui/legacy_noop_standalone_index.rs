use graphql_orm::prelude::*;

#[derive(GraphQLEntity, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(table = "records", backend = "sqlite")]
#[index(columns = ["id"])]
struct LegacyStandaloneIndex {
    #[primary_key]
    pub id: String,
}

fn main() {}
