use graphql_orm::async_graphql::SimpleObject;
use graphql_orm::prelude::*;

#[derive(
    GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
)]
#[graphql_entity(backend = "sqlite", table = "ui_ok_labels", plural = "UiOkLabels")]
struct UiOkLabel {
    #[primary_key]
    #[sortable]
    id: String,
    note_id: String,
    label: String,
}

impl graphql_orm::graphql::loaders::BatchLoadEntity<graphql_orm::SqliteBackend> for UiOkLabel {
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

// 1. Standard SimpleObject + #[graphql(complex)] + GraphQLRelations with #[graphql(skip)].
#[derive(
    GraphQLEntity,
    graphql_orm_macros::GraphQLRelations,
    SimpleObject,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex)]
#[graphql_entity(backend = "sqlite", table = "ui_ok_rel_notes", plural = "UiOkRelNotes")]
#[graphql_orm(search(index = true))]
struct UiOkRelationsNote {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(searchable(weight = "A"))]
    title: String,
    #[graphql(skip)]
    #[graphql_orm(search_relation(fields = ["label"]))]
    #[relation(target = "UiOkLabel", from = "id", to = "note_id", multiple, emit_fk = false)]
    labels: Vec<UiOkLabel>,
}

// 2. Composed complex object mounted with bare #[graphql_complex_object].
#[derive(
    GraphQLEntity,
    graphql_orm_macros::GraphQLRelations,
    SimpleObject,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex)]
#[graphql_orm(compose_complex_object)]
#[graphql_entity(backend = "sqlite", table = "ui_ok_comp_notes", plural = "UiOkCompNotes")]
#[graphql_orm(search(index = true))]
struct UiOkComposedNote {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(searchable(weight = "A"))]
    title: String,
    #[graphql(skip)]
    #[graphql_orm(search_relation(fields = ["label"]))]
    #[relation(target = "UiOkLabel", from = "id", to = "note_id", multiple, emit_fk = false)]
    labels: Vec<UiOkLabel>,
}

#[graphql_orm_macros::graphql_complex_object]
impl UiOkComposedNote {
    async fn extra(&self) -> &str {
        "ok"
    }
}

// 3. #[graphql_policy_object] + GraphQLRelations + SimpleObject with #[graphql(skip)].
#[graphql_orm::graphql_policy_object]
#[derive(
    GraphQLEntity,
    graphql_orm_macros::GraphQLRelations,
    SimpleObject,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex)]
#[graphql_entity(backend = "sqlite", table = "ui_ok_pol_notes", plural = "UiOkPolNotes")]
#[graphql_orm(search(index = true))]
struct UiOkPolicyNote {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(searchable(weight = "A"))]
    title: String,
    #[graphql(skip)]
    #[graphql_orm(search_relation(fields = ["label"]))]
    #[relation(target = "UiOkLabel", from = "id", to = "note_id", multiple, emit_fk = false)]
    labels: Vec<UiOkLabel>,
}

// 4. Delegated SimpleObject exposing the relation field directly (no skip/guard/visible).
#[derive(GraphQLEntity, SimpleObject, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql(complex)]
#[graphql_entity(backend = "sqlite", table = "ui_ok_del_notes", plural = "UiOkDelNotes")]
#[graphql_orm(search(index = true))]
struct UiOkDelegatedNote {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(searchable(weight = "A"))]
    title: String,
    #[graphql_orm(search_relation(fields = ["label"]))]
    #[relation(target = "UiOkLabel", from = "id", to = "note_id", multiple, emit_fk = false)]
    labels: Vec<UiOkLabel>,
}

#[graphql_orm::async_graphql::ComplexObject]
impl UiOkDelegatedNote {}

// 5. schema_only + GraphQLRelations with #[graphql(skip)].
#[derive(
    GraphQLEntity,
    graphql_orm_macros::GraphQLRelations,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql_entity(
    backend = "sqlite",
    table = "ui_ok_so_notes",
    plural = "UiOkSoNotes",
    schema_only = true
)]
#[graphql_orm(search(index = true))]
struct UiOkSchemaOnlyNote {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(searchable(weight = "A"))]
    title: String,
    #[graphql(skip)]
    #[graphql_orm(search_relation(fields = ["label"]))]
    #[relation(target = "UiOkLabel", from = "id", to = "note_id", multiple, emit_fk = false)]
    labels: Vec<UiOkLabel>,
}

// 6. RepositoryEntity with unrestricted relation.
#[derive(
    graphql_orm_macros::RepositoryEntity,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[repository_entity(backend = "sqlite", table = "ui_ok_repo_notes", plural = "UiOkRepoNotes")]
#[graphql_orm(search(index = true))]
struct UiOkRepositoryNote {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(searchable(weight = "A"))]
    title: String,
    #[graphql_orm(search_relation(fields = ["label"]))]
    #[relation(target = "UiOkLabel", from = "id", to = "note_id", multiple, emit_fk = false)]
    labels: Vec<UiOkLabel>,
}

fn main() {}
