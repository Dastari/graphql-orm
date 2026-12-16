use graphql_orm::prelude::*;

#[derive(Clone, Debug, async_graphql::InputObject)]
struct LineAudit {
    reason: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "keyed_lines",
    plural = "KeyedLines",
    default_sort = "batch_no ASC",
    mutation_shapes = "update,delete",
    transient_input(type = "LineAudit", on = "update", name = "key")
)]
struct KeyedLine {
    #[primary_key]
    #[sortable]
    batch_no: String,
    #[primary_key]
    #[sortable]
    line_no: i32,
    note: String,
}

fn main() {}
