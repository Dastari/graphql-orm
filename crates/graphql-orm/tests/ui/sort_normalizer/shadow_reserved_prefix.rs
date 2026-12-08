use graphql_orm::prelude::*;

#[derive(GraphQLEntity)]
#[graphql_entity(table = "devices", backend = "sqlite")]
struct Device {
    #[primary_key]
    #[sortable]
    id: String,
    #[sortable]
    #[graphql_orm(
        sort_normalizer = IpAddrSortNormalizer,
        sort_column = "__gom_ip_sort"
    )]
    ip_address: Option<String>,
}

fn main() {}
