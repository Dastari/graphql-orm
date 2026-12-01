use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug)]
#[graphql_entity(
    table = "upsert_nonpersisted_targets",
    plural = "UpsertNonpersistedTargets",
    upsert = "label"
)]
struct UpsertNonpersistedTarget {
    #[primary_key]
    #[sortable]
    pub id: String,

    #[skip_db]
    pub label: String,
}

fn main() {}
