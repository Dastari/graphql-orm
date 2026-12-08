use graphql_orm::prelude::*;

#[derive(GraphQLEntity)]
#[graphql_entity(table = "owners", backend = "sqlite")]
struct Owner {
    #[primary_key]
    #[sortable]
    id: String,
}

#[derive(GraphQLEntity)]
#[graphql_entity(table = "devices", backend = "sqlite")]
struct Device {
    #[primary_key]
    #[sortable]
    id: String,
    owner_id: String,
    #[sortable]
    #[relation(target = "Owner", from = "owner_id", to = "id")]
    #[graphql_orm(sort_normalizer = IpAddrSortNormalizer)]
    owner: Option<Owner>,
}

fn main() {}
