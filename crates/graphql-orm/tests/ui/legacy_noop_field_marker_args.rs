use graphql_orm::prelude::*;

#[derive(GraphQLEntity, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(table = "records", backend = "sqlite")]
struct LegacyMarkerArgs {
    #[primary_key = true]
    pub id: String,
}

fn main() {}
