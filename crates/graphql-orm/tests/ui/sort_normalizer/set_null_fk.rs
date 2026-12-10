use graphql_orm::prelude::*;

#[derive(GraphQLEntity)]
#[graphql_entity(table = "parents", backend = "sqlite")]
struct Parent {
    #[primary_key]
    #[sortable]
    id: String,
}

#[derive(GraphQLEntity)]
#[graphql_entity(table = "children", backend = "sqlite")]
struct Child {
    #[primary_key]
    #[sortable]
    id: String,
    #[sortable]
    #[graphql_orm(sort_normalizer = IpAddrSortNormalizer)]
    parent_id: Option<String>,
    #[relation(target = "Parent", from = "parent_id", to = "id", on_delete = "set_null")]
    parent: Option<Parent>,
}

fn main() {}
