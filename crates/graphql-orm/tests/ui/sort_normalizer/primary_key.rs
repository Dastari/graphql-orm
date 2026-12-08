use graphql_orm::prelude::*;

#[derive(GraphQLEntity)]
#[graphql_entity(table = "devices", backend = "sqlite")]
struct Device {
    #[primary_key]
    #[sortable]
    #[graphql_orm(sort_normalizer = IpAddrSortNormalizer)]
    id: String,
}

fn main() {}
