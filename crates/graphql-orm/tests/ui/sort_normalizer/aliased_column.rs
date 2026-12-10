use graphql_orm::prelude::*;

#[derive(GraphQLEntity)]
#[graphql_entity(table = "devices", backend = "sqlite")]
struct Device {
    #[primary_key]
    #[sortable]
    id: String,
    #[sortable]
    #[graphql_orm(db_column = "ip_address", sort_normalizer = IpAddrSortNormalizer)]
    ip_address: Option<String>,
    #[graphql_orm(db_column = "ip_address")]
    ip_alias: Option<String>,
}

fn main() {}
