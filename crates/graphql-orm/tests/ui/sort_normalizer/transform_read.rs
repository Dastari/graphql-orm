use graphql_orm::prelude::*;

fn identity(v: String) -> String {
    v
}

#[derive(GraphQLEntity)]
#[graphql_entity(table = "devices", backend = "sqlite")]
struct Device {
    #[primary_key]
    #[sortable]
    id: String,
    #[sortable]
    #[transform(read = "identity")]
    #[graphql_orm(sort_normalizer = IpAddrSortNormalizer)]
    ip_address: String,
}

fn main() {}
