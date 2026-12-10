use graphql_orm::prelude::*;

#[derive(GraphQLEntity)]
#[graphql_entity(table = "devices", backend = "sqlite")]
struct Device {
    #[primary_key]
    #[sortable]
    id: String,
    #[sortable]
    #[skip_db]
    #[graphql_orm(sort_normalizer = IpAddrSortNormalizer)]
    computed_ip: String,
}

fn main() {}
