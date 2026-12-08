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
        sort_column = "this_shadow_column_name_is_deliberately_longer_than_sixty_three_bytes"
    )]
    ip_address: Option<String>,
}

fn main() {}
