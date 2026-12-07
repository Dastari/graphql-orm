use graphql_orm::prelude::*;

#[derive(GraphQLEntity, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(table = "records", backend = "sqlite")]
#[graphql_orm(unknown_option)]
struct LegacyUnknownEntityOrmOption {
    #[primary_key]
    pub id: String,
}

fn main() {}
