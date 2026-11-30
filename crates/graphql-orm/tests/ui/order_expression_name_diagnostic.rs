use graphql_orm::prelude::GraphQLEntity;

#[derive(GraphQLEntity)]
#[graphql_entity(table = "records", backend = "sqlite")]
#[graphql_orm(
    order_expression(name = "LabelLength", expression = "length(label)"),
    order_expression(name = "LabelLength", expression = "length(id)"),
)]
struct Record {
    #[primary_key]
    id: String,
    label: String,
}

#[derive(GraphQLEntity)]
#[graphql_entity(table = "entries", backend = "sqlite")]
#[graphql_orm(order_expression(name = "SortRank", expression = "length(id)"))]
struct Entry {
    #[primary_key]
    id: String,
    #[sortable]
    #[graphql(name = "sort_rank")]
    rank: i32,
}

fn main() {}
