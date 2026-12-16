// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(any(feature = "postgres", feature = "_mssql"))]

//! Generated GraphQL composite-key create, update and delete (#1617) expand
//! and are catalogued on PostgreSQL and on `external_writable` SQL Server.
//! The SQLite contract suite executes the same pipeline end to end; the
//! macro tests pin each backend's exact-key SQL.

use graphql_orm::graphql::orm::GraphqlOperationKind;
use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "batch_lines",
        plural = "BatchLines",
        default_sort = "batch_no ASC, line_no ASC",
        mutation_shapes = "create,update,delete"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "dbo.BatchLines",
        plural = "BatchLines",
        default_sort = "batch_no ASC, line_no ASC",
        mutation_shapes = "create,update,delete"
    )
)]
struct BatchLine {
    #[primary_key]
    #[sortable]
    batch_no: String,
    #[primary_key]
    #[sortable]
    line_no: i64,
    note: String,
    #[graphql_orm(version = "managed", default = "0")]
    version: i64,
}

/// Selects a subset: only `delete` is generated.
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "batch_marks",
        plural = "BatchMarks",
        default_sort = "batch_no ASC, mark ASC",
        mutation_shapes = "delete"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "dbo.BatchMarks",
        plural = "BatchMarks",
        default_sort = "batch_no ASC, mark ASC",
        mutation_shapes = "delete"
    )
)]
struct BatchMark {
    #[primary_key]
    #[sortable]
    batch_no: String,
    #[primary_key]
    #[sortable]
    mark: String,
    label: String,
}

#[cfg(feature = "postgres")]
schema_roots! { backend: "postgres", query_custom_ops: [], entities: [BatchLine, BatchMark] }
#[cfg(feature = "_mssql")]
schema_roots! {
    schema_policy: "external_writable",
    query_custom_ops: [],
    entities: [BatchLine, BatchMark],
}

fn arguments(field: &str) -> Vec<(String, String)> {
    let catalog = graphql_orm_operation_catalog();
    let operation = catalog
        .operations()
        .iter()
        .find(|operation| operation.field_name() == field)
        .unwrap_or_else(|| panic!("{field} is catalogued"));
    operation
        .arguments()
        .iter()
        .map(|argument| {
            (
                argument.graphql_name().to_owned(),
                argument.graphql_type().to_owned(),
            )
        })
        .collect()
}

#[test]
fn composite_key_writes_are_catalogued_with_their_complete_key_argument() {
    let catalog = graphql_orm_operation_catalog();
    let mut writes: Vec<_> = catalog
        .operations()
        .iter()
        .filter(|operation| operation.kind() == GraphqlOperationKind::Mutation)
        .map(|operation| operation.field_name().to_owned())
        .collect();
    writes.sort();
    assert_eq!(
        writes,
        [
            "createBatchLine",
            "deleteBatchLine",
            "deleteBatchMark",
            "updateBatchLine",
        ]
    );
    assert_eq!(
        arguments("createBatchLine"),
        [("input".to_owned(), "CreateBatchLineInput!".to_owned())]
    );
    assert_eq!(
        arguments("updateBatchLine"),
        [
            ("key".to_owned(), "BatchLineKeyInput!".to_owned()),
            ("input".to_owned(), "UpdateBatchLineInput!".to_owned()),
            ("expectedVersion".to_owned(), "Int".to_owned()),
        ]
    );
    assert_eq!(
        arguments("deleteBatchLine"),
        [
            ("key".to_owned(), "BatchLineKeyInput!".to_owned()),
            ("expectedVersion".to_owned(), "Int".to_owned()),
        ]
    );
    assert_eq!(
        arguments("deleteBatchMark"),
        [("key".to_owned(), "BatchMarkKeyInput!".to_owned())]
    );
}

#[allow(dead_code)]
#[cfg(feature = "postgres")]
type Backend = PostgresBackend;
#[allow(dead_code)]
#[cfg(feature = "_mssql")]
type Backend = MssqlBackend;

/// The opted-in entity keeps the composite repository writes as well.
#[allow(dead_code)]
async fn repository_writes(db: &Database<Backend>) -> graphql_orm::Result<()> {
    let key = BatchLineKey {
        batch_no: "B-1".into(),
        line_no: 1,
    };
    let _ = BatchLine::insert(
        db,
        CreateBatchLineInput {
            batch_no: key.batch_no.clone(),
            line_no: key.line_no,
            note: "note".into(),
        },
    )
    .await?;
    let _ = BatchLine::update_by_key(
        db,
        &key,
        UpdateBatchLineInput {
            note: Some("changed".into()),
        },
    )
    .await?;
    let _ = BatchLine::delete_by_key(db, &key).await?;
    Ok(())
}
