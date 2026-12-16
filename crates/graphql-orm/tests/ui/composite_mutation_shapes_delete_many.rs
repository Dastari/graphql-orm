use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "bulk_delete_lines",
    plural = "BulkDeleteLines",
    default_sort = "batch_no ASC",
    mutation_shapes = "delete_many"
)]
struct BulkDeleteLine {
    #[primary_key]
    #[sortable]
    batch_no: String,
    #[primary_key]
    #[sortable]
    line_no: i32,
    note: String,
}

fn main() {}
