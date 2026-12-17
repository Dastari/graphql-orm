use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "items",
    plural = "MismatchedPkViews",
    schema_policy = "external_read_only",
    subscriptions = true,
    changed_source = "companion"
)]
struct MismatchedPkView {
    #[primary_key]
    #[sortable]
    alt_id: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "items",
    plural = "Items",
    changed_companions = ["MismatchedPkView"]
)]
struct SourceRecord {
    #[primary_key]
    #[sortable]
    id: String,
}

impl ChangedCompanion<SourceRecord, SqliteBackend> for MismatchedPkView {
    fn project(source: &SourceRecord) -> Self {
        Self {
            alt_id: source.id.clone(),
        }
    }
}

fn main() {}
