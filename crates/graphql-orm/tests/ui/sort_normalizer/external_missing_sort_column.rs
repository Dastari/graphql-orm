use graphql_orm::prelude::*;

#[derive(GraphQLEntity)]
#[graphql_entity(
    table = "devices",
    backend = "sqlite",
    schema_policy = "external_read_only"
)]
struct Device {
    #[primary_key]
    #[sortable]
    id: String,
    #[sortable]
    #[graphql_orm(sort_normalizer = IpAddrSortNormalizer)]
    ip_address: Option<String>,
}

fn main() {}
