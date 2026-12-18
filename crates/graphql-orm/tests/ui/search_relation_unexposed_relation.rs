use graphql_orm::async_graphql::{Context, Guard, SimpleObject};
use graphql_orm::prelude::*;

struct AdminGuard;

impl Guard for AdminGuard {
    async fn check(&self, _ctx: &Context<'_>) -> graphql_orm::async_graphql::Result<()> {
        Ok(())
    }
}

#[derive(
    GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
)]
#[graphql_entity(backend = "sqlite", table = "ui_rel_labels", plural = "UiRelLabels")]
struct UiRelLabel {
    #[primary_key]
    #[sortable]
    id: String,
    note_id: String,
    label: String,
}

impl graphql_orm::graphql::loaders::BatchLoadEntity<graphql_orm::SqliteBackend> for UiRelLabel {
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

// 1. Plain GraphQLEntity does not emit relation resolvers on its generated #[Object].
#[derive(GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "ui_plain_notes", plural = "UiPlainNotes")]
#[graphql_orm(search(index = true))]
#[graphql(rename_fields = "camelCase")]
struct UiPlainNote {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(searchable(weight = "A"))]
    title: String,
    #[graphql_orm(search_relation(fields = ["label"]))]
    #[relation(target = "UiRelLabel", from = "id", to = "note_id", multiple, emit_fk = false)]
    labels: Vec<UiRelLabel>,
}

// 2. Externally owned SimpleObject without GraphQLRelations skipping the relation field.
#[derive(GraphQLEntity, SimpleObject, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql(complex, rename_fields = "camelCase")]
#[graphql_entity(backend = "sqlite", table = "ui_skip_notes", plural = "UiSkipNotes")]
#[graphql_orm(search(index = true))]
struct UiSkippedDelegatedNote {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(searchable(weight = "A"))]
    title: String,
    #[graphql(skip)]
    #[graphql_orm(search_relation(fields = ["label"]))]
    #[relation(target = "UiRelLabel", from = "id", to = "note_id", multiple, emit_fk = false)]
    skipped_labels: Vec<UiRelLabel>,
    #[graphql(skip_output)]
    #[graphql_orm(search_relation(fields = ["label"]))]
    #[relation(target = "UiRelLabel", from = "id", to = "note_id", multiple, emit_fk = false)]
    skip_output_labels: Vec<UiRelLabel>,
}

#[graphql_orm::async_graphql::ComplexObject]
impl UiSkippedDelegatedNote {}

// 3. Composed complex object whose GraphQLRelations wrapper is never mounted.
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
#[graphql_orm(compose_complex_object)]
#[graphql_entity(backend = "sqlite", table = "ui_unmounted_notes", plural = "UiUnmountedNotes")]
#[graphql_orm(search(index = true))]
struct UiUnmountedComposedNote {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(searchable(weight = "A"))]
    title: String,
    #[graphql(skip)]
    #[graphql_orm(search_relation(fields = ["label"]))]
    #[relation(target = "UiRelLabel", from = "id", to = "note_id", multiple, emit_fk = false)]
    labels: Vec<UiRelLabel>,
}

#[graphql_orm::async_graphql::ComplexObject]
impl UiUnmountedComposedNote {}

// 4. Composed complex object mounted with a custom guard on #[graphql_complex_object(...)].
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
#[graphql_orm(compose_complex_object)]
#[graphql_entity(backend = "sqlite", table = "ui_guarded_composed_notes", plural = "UiGuardedComposedNotes")]
#[graphql_orm(search(index = true))]
struct UiGuardedComposedNote {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(searchable(weight = "A"))]
    title: String,
    #[graphql(skip)]
    #[graphql_orm(search_relation(fields = ["label"]))]
    #[relation(target = "UiRelLabel", from = "id", to = "note_id", multiple, emit_fk = false)]
    labels: Vec<UiRelLabel>,
}

#[graphql_orm_macros::graphql_complex_object(guard = "AdminGuard")]
impl UiGuardedComposedNote {}

// 5. schema_only SimpleObject without GraphQLRelations skipping the relation field.
#[derive(GraphQLEntity, SimpleObject, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "ui_schema_only_skip_notes",
    plural = "UiSchemaOnlySkipNotes",
    schema_only = true
)]
#[graphql_orm(search(index = true))]
#[graphql(rename_fields = "camelCase")]
struct UiSchemaOnlySkippedNote {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(searchable(weight = "A"))]
    title: String,
    #[graphql(skip)]
    #[graphql_orm(search_relation(fields = ["label"]))]
    #[relation(target = "UiRelLabel", from = "id", to = "note_id", multiple, emit_fk = false)]
    labels: Vec<UiRelLabel>,
}

fn main() {}
