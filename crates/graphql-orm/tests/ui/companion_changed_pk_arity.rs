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
    id: String,
    #[primary_key]
    region: String,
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
            id: source.id.clone(),
            region: String::new(),
        }
    }
}

fn main() {}
