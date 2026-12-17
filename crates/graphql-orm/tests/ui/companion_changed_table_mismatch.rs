use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "other_items",
    plural = "OtherItems",
    schema_policy = "external_read_only",
    subscriptions = true,
    changed_source = "companion"
)]
struct OtherTableView {
    #[primary_key]
    #[sortable]
    id: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "items",
    plural = "Items",
    changed_companions = ["OtherTableView"]
)]
struct SourceRecord {
    #[primary_key]
    #[sortable]
    id: String,
}

impl ChangedCompanion<SourceRecord, SqliteBackend> for OtherTableView {
    fn project(source: &SourceRecord) -> Self {
        Self {
            id: source.id.clone(),
        }
    }
}

fn main() {}
