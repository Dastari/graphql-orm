use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug)]
#[graphql_entity(
    table = "upsert_unknown_targets",
    plural = "UpsertUnknownTargets",
    upsert = "id, missing"
)]
struct UpsertUnknownTarget {
    #[primary_key]
    #[sortable]
    pub id: String,
}

fn main() {}
