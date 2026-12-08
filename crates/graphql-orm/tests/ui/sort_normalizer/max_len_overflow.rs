use graphql_orm::prelude::*;

struct TooLongNormalizer;

impl SortNormalizer<str> for TooLongNormalizer {
    const ID: &'static str = "test.overflow.v1";
    const MAX_LEN: usize = 257;

    fn sort_key(value: &str) -> Vec<u8> {
        value.as_bytes().to_vec()
    }
}

#[derive(GraphQLEntity)]
#[graphql_entity(table = "devices", backend = "sqlite")]
struct Device {
    #[primary_key]
    #[sortable]
    id: String,
    #[sortable]
    #[graphql_orm(sort_normalizer = TooLongNormalizer)]
    ip_address: Option<String>,
}

fn main() {}
