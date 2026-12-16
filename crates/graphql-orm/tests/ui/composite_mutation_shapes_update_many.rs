use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "bulk_update_lines",
    plural = "BulkUpdateLines",
    default_sort = "batch_no ASC",
    mutation_shapes = "update,update_many"
)]
struct BulkUpdateLine {
    #[primary_key]
    #[sortable]
    batch_no: String,
    #[primary_key]
    #[sortable]
    line_no: i32,
    note: String,
}

fn main() {}
