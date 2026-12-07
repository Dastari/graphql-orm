use graphql_orm::prelude::*;

#[derive(GraphQLEntity, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(table = "records", backend = "sqlite")]
struct LegacyUnknownFieldOrmOption {
    #[primary_key]
    pub id: String,
    #[graphql_orm(unknown_option)]
    pub title: String,
}

fn main() {}
