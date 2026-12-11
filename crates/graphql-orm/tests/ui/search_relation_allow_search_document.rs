use graphql_orm::async_graphql::SimpleObject;
use graphql_orm::prelude::*;

#[derive(GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "ui_labels", plural = "UiLabels")]
struct UiLabel {
    #[primary_key]
    #[sortable]
    id: String,
    note_id: String,
    #[graphql_orm(private, allow_search_document)]
    label: String,
}

#[derive(GraphQLEntity, SimpleObject, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql(complex)]
#[graphql_entity(backend = "sqlite", table = "ui_notes", plural = "UiNotes")]
#[graphql_orm(search(index = true))]
struct UiNote {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(searchable(weight = "A"))]
    title: String,
    #[graphql_orm(search_relation(fields = ["label"]))]
    #[relation(target = "UiLabel", from = "id", to = "note_id", multiple, emit_fk = false)]
    labels: Vec<UiLabel>,
}

#[graphql_orm::async_graphql::ComplexObject]
impl UiNote {}

fn main() {}
