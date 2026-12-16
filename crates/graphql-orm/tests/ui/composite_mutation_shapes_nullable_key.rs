use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "nullable_lines",
    plural = "NullableLines",
    default_sort = "batch_no ASC",
    mutation_shapes = "create,update,delete"
)]
struct NullableLine {
    #[primary_key]
    #[sortable]
    batch_no: String,
    #[primary_key]
    #[sortable]
    line_no: Option<i32>,
    note: String,
}

fn main() {}
