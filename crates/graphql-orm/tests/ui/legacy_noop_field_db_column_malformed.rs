use graphql_orm::prelude::*;

#[derive(GraphQLEntity, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(table = "records", backend = "sqlite")]
struct LegacyMalformedDbColumn {
    #[primary_key]
    pub id: String,
    #[db_column("title_col")]
    pub title: String,
}

fn main() {}
