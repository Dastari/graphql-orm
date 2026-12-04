use graphql_orm::prelude::*;

#[derive(GraphQLEntity)]
#[graphql_entity(table = "items", backend = "sqlite")]
#[graphql_orm(derived_scalar(
    name = "due_state",
    expression = "CASE WHEN due_text <= '2023-02-30' THEN 'due' ELSE 'future' END",
))]
struct Item {
    #[primary_key]
    id: String,
    #[filterable(type = "date")]
    due_text: String,
}

fn main() {}
