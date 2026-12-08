use graphql_orm::prelude::*;

#[derive(GraphQLEntity)]
#[graphql_entity(table = "devices", backend = "sqlite")]
struct Device {
    #[primary_key]
    #[sortable]
    id: String,
    #[sortable]
    #[graphql_orm(json, sort_normalizer = IpAddrSortNormalizer)]
    payload: String,
}

fn main() {}
