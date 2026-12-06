use graphql_orm::async_graphql::SimpleObject;
use graphql_orm::prelude::*;

struct AdminGuard;

impl graphql_orm::async_graphql::Guard for AdminGuard {
    async fn check(
        &self,
        _ctx: &graphql_orm::async_graphql::Context<'_>,
    ) -> graphql_orm::async_graphql::Result<()> {
        Ok(())
    }
}

#[derive(SimpleObject, GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql(complex)]
#[graphql_entity(backend = "sqlite", table = "ui_hidden_labels", plural = "UiHiddenLabels")]
struct UiHiddenLabel {
    #[primary_key]
    #[sortable]
    id: String,
    note_id: String,
    #[graphql(skip)]
    skipped: String,
    #[graphql(visible = false)]
    hidden_visible: String,
    #[graphql(guard = "AdminGuard")]
    guarded: String,
}

#[graphql_orm::async_graphql::ComplexObject]
impl UiHiddenLabel {}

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
    #[graphql_orm(search_relation(fields = ["skipped", "hidden_visible", "guarded"]))]
    #[relation(
        target = "UiHiddenLabel",
        from = "id",
        to = "note_id",
        multiple,
        emit_fk = false
    )]
    labels: Vec<UiHiddenLabel>,
}

#[graphql_orm::async_graphql::ComplexObject]
impl UiNote {}

fn main() {}
