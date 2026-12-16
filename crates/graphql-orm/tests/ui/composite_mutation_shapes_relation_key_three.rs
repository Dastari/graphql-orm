use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "batches", plural = "Batches", default_sort = "id ASC")]
struct Batch {
    #[primary_key]
    #[sortable]
    id: String,
    label: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "related_lines",
    plural = "RelatedLines",
    default_sort = "batch_no ASC",
    mutation_shapes = "create,update,delete"
)]
struct RelatedLine {
    #[primary_key]
    #[sortable]
    batch_no: String,
    #[primary_key]
    line_no: i32,
    #[primary_key]
    #[relation(target = "Batch", from = "batch_no", to = "id")]
    batch: Option<Batch>,
    note: String,
}

fn main() {}
