use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "upsert_lines",
    plural = "UpsertLines",
    default_sort = "batch_no ASC",
    upsert = "batch_no, line_no",
    mutation_shapes = "create,upsert"
)]
struct UpsertLine {
    #[primary_key]
    #[sortable]
    batch_no: String,
    #[primary_key]
    #[sortable]
    line_no: i32,
    note: String,
}

fn main() {}
