use graphql_orm::prelude::*;

// A composite-key entity generates no GraphQL create without mutation_shapes.
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "lines",
    plural = "Lines",
    default_sort = "batch_no ASC",
    create_acknowledge = true,
)]
struct Line {
    #[primary_key]
    #[sortable]
    batch_no: String,
    #[primary_key]
    #[sortable]
    line_no: i32,
    note: String,
}

fn main() {}
