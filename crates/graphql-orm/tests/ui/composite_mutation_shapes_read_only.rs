use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "read_only_lines",
    plural = "ReadOnlyLines",
    default_sort = "batch_no ASC",
    schema_policy = "external_read_only",
    mutation_shapes = "create"
)]
struct ReadOnlyLine {
    #[primary_key]
    #[sortable]
    batch_no: String,
    #[primary_key]
    #[sortable]
    line_no: i32,
    note: String,
}

fn main() {}
