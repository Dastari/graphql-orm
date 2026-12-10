use graphql_orm::prelude::*;

#[derive(GraphQLEntity)]
#[graphql_entity(table = "devices", backend = "sqlite")]
struct Device {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(sort_normalizer = IpAddrSortNormalizer)]
    ip_address: Option<String>,
}

fn main() {}
