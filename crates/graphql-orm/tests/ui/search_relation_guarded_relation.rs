use graphql_orm::async_graphql::{Context, Guard, SimpleObject};
use graphql_orm::prelude::*;

struct AdminGuard;

impl Guard for AdminGuard {
    async fn check(&self, _ctx: &Context<'_>) -> graphql_orm::async_graphql::Result<()> {
        Ok(())
    }
}

fn is_visible(_ctx: &Context<'_>) -> bool {
    false
}

#[derive(
    GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
)]
#[graphql_entity(backend = "sqlite", table = "ui_guard_labels", plural = "UiGuardLabels")]
struct UiGuardLabel {
    #[primary_key]
    #[sortable]
    id: String,
    note_id: String,
    label: String,
}

impl graphql_orm::graphql::loaders::BatchLoadEntity<graphql_orm::SqliteBackend> for UiGuardLabel {
    fn batch_column() -> &'static str {
        "note_id"
    }

    fn batch_key_from_row(
        row: &graphql_orm::sqlx::sqlite::SqliteRow,
    ) -> graphql_orm::Result<String> {
        use graphql_orm::sqlx::Row;
        Ok(row.try_get::<String, _>("note_id")?)
    }
}

// 1. Delegated relation with visible = false.
#[derive(GraphQLEntity, SimpleObject, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql(complex, rename_fields = "camelCase")]
#[graphql_entity(backend = "sqlite", table = "ui_vis_false_notes", plural = "UiVisFalseNotes")]
#[graphql_orm(search(index = true))]
struct UiVisibleFalseNote {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(searchable(weight = "A"))]
    title: String,
    #[graphql(visible = false)]
    #[graphql_orm(search_relation(fields = ["label"]))]
    #[relation(target = "UiGuardLabel", from = "id", to = "note_id", multiple, emit_fk = false)]
    labels: Vec<UiGuardLabel>,
}

#[graphql_orm::async_graphql::ComplexObject]
impl UiVisibleFalseNote {}

// 2. Delegated relation with dynamic visible = "is_visible".
#[derive(GraphQLEntity, SimpleObject, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql(complex, rename_fields = "camelCase")]
#[graphql_entity(backend = "sqlite", table = "ui_vis_fn_notes", plural = "UiVisFnNotes")]
#[graphql_orm(search(index = true))]
struct UiVisibleFnNote {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(searchable(weight = "A"))]
    title: String,
    #[graphql(visible = "is_visible")]
    #[graphql_orm(search_relation(fields = ["label"]))]
    #[relation(target = "UiGuardLabel", from = "id", to = "note_id", multiple, emit_fk = false)]
    labels: Vec<UiGuardLabel>,
}

#[graphql_orm::async_graphql::ComplexObject]
impl UiVisibleFnNote {}

// 3. Delegated relation with guard = "AdminGuard".
#[derive(GraphQLEntity, SimpleObject, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql(complex, rename_fields = "camelCase")]
#[graphql_entity(backend = "sqlite", table = "ui_guard_rel_notes", plural = "UiGuardRelNotes")]
#[graphql_orm(search(index = true))]
struct UiGuardedRelationNote {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(searchable(weight = "A"))]
    title: String,
    #[graphql(guard = "AdminGuard")]
    #[graphql_orm(search_relation(fields = ["label"]))]
    #[relation(target = "UiGuardLabel", from = "id", to = "note_id", multiple, emit_fk = false)]
    labels: Vec<UiGuardLabel>,
}

#[graphql_orm::async_graphql::ComplexObject]
impl UiGuardedRelationNote {}

// 4. GraphQLRelations with struct-level guard = "AdminGuard".
#[derive(
    GraphQLEntity,
    graphql_orm_macros::GraphQLRelations,
    SimpleObject,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex, guard = "AdminGuard", rename_fields = "camelCase")]
#[graphql_entity(backend = "sqlite", table = "ui_struct_guard_notes", plural = "UiStructGuardNotes")]
#[graphql_orm(search(index = true))]
struct UiStructGuardedRelationsNote {
    #[primary_key]
    #[sortable]
    id: String,
    title: String,
    #[graphql(skip)]
    #[graphql_orm(search_relation(fields = ["label"]))]
    #[relation(target = "UiGuardLabel", from = "id", to = "note_id", multiple, emit_fk = false)]
    labels: Vec<UiGuardLabel>,
}

// 5. GraphQLRelations with field-level guard = "AdminGuard" alongside skip.
#[derive(
    GraphQLEntity,
    graphql_orm_macros::GraphQLRelations,
    SimpleObject,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex, rename_fields = "camelCase")]
#[graphql_entity(backend = "sqlite", table = "ui_rel_guard_notes", plural = "UiRelGuardNotes")]
#[graphql_orm(search(index = true))]
struct UiFieldGuardedRelationsNote {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(searchable(weight = "A"))]
    title: String,
    #[graphql(skip, guard = "AdminGuard")]
    #[graphql_orm(search_relation(fields = ["label"]))]
    #[relation(target = "UiGuardLabel", from = "id", to = "note_id", multiple, emit_fk = false)]
    labels: Vec<UiGuardLabel>,
}

// 6. RepositoryEntity with #[graphql(skip)] on relation field.
#[derive(
    graphql_orm_macros::RepositoryEntity,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[repository_entity(backend = "sqlite", table = "ui_repo_skip_notes", plural = "UiRepoSkipNotes")]
#[graphql_orm(search(index = true))]
#[graphql(rename_fields = "camelCase")]
struct UiRepositorySkippedNote {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(searchable(weight = "A"))]
    title: String,
    #[graphql(skip)]
    #[graphql_orm(search_relation(fields = ["label"]))]
    #[relation(target = "UiGuardLabel", from = "id", to = "note_id", multiple, emit_fk = false)]
    labels: Vec<UiGuardLabel>,
}

fn main() {}
