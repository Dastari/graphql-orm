use graphql_orm::prelude::*;

#[derive(
    GraphQLEntity,
    GraphQLOperations,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql_entity(
    table = "upsert_composite_targets",
    plural = "UpsertCompositeTargets",
    upsert = "region, slot_number"
)]
struct UpsertCompositeTarget {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    pub region: String,

    #[primary_key]
    #[graphql_orm(auto_generated = false, db_column = "slot_number")]
    pub slot: i64,

    #[sortable]
    pub label: String,
}

fn main() {}
