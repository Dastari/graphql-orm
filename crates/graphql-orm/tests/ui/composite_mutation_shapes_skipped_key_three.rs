use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "skipped_lines",
    plural = "SkippedLines",
    default_sort = "batch_no ASC",
    mutation_shapes = "create,update,delete"
)]
struct SkippedLine {
    #[primary_key]
    #[sortable]
    batch_no: String,
    #[primary_key]
    line_no: i32,
    #[primary_key]
    #[skip_db]
    extra: String,
    note: String,
}

fn main() {}
