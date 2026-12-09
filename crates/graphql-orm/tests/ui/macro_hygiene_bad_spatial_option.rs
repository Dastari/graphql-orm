use graphql_orm::prelude::GraphQLEntity;

#[derive(GraphQLEntity)]
#[graphql_entity(table = "places", backend = "sqlite")]
struct Place {
    #[primary_key]
    id: String,
    #[graphql_orm(spatial(kind = "geometry", unknown_flag))]
    location: graphql_orm::serde_json::Value,
}

fn main() {}
