use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "delete_outcomes", mutation_shapes = "delete")]
struct GeneratedDeleteOutcome {
    #[primary_key]
    #[sortable]
    id: String,
}

fn main() {
    let _ = GeneratedDeleteOutcomeMutations;
}
