use graphql_orm::prelude::*;

struct ZeroLenNormalizer;

impl SortNormalizer<str> for ZeroLenNormalizer {
    const ID: &'static str = "test.zero.v1";
    const MAX_LEN: usize = 0;

    fn sort_key(_value: &str) -> Vec<u8> {
        Vec::new()
    }
}

#[derive(GraphQLEntity)]
#[graphql_entity(table = "devices", backend = "sqlite")]
struct Device {
    #[primary_key]
    #[sortable]
    id: String,
    #[sortable]
    #[graphql_orm(sort_normalizer = ZeroLenNormalizer)]
    ip_address: Option<String>,
}

fn main() {}
