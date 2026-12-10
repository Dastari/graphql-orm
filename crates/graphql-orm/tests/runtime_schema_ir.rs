//! Acceptance tests for static conversion into the runtime schema IR.

#[path = "runtime_schema_ir/single_backend.rs"]
mod single_backend;

#[cfg(any(feature = "postgres", all(feature = "sqlite", feature = "_mssql")))]
use graphql_orm::graphql::orm::{DatabaseBackend, Entity, RuntimeSchema};
#[cfg(any(feature = "postgres", all(feature = "sqlite", feature = "_mssql")))]
use graphql_orm_macros::GraphQLSchemaEntity;

#[cfg(feature = "postgres")]
#[derive(GraphQLSchemaEntity, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
#[graphql_entity(
    backend = "postgres",
    table = "records",
    plural = "Records",
    default_sort = "id ASC"
)]
struct PostgresRecord {
    #[primary_key]
    id: i64,
    title: String,
    #[json_field]
    details: serde_json::Value,
}

#[cfg(feature = "postgres")]
#[test]
fn postgres_quoted_metadata_converts_to_portable_names() {
    let backend = DatabaseBackend::Postgres;
    let bare = PostgresRecord::metadata();
    let mut quoted = bare.clone();
    quoted.table_name = r#""records""#;
    quoted.fields[0].name = r#""id""#;
    quoted.primary_keys = Box::new([r#""id""#]);
    quoted.primary_key = r#""id""#;
    quoted.default_sort = r#""id" ASC"#;
    for convert in [
        RuntimeSchema::from_static_entities_with_backend,
        RuntimeSchema::from_static_entities_for_repository_with_backend,
    ] {
        let expected = convert(&[bare], backend).unwrap().validate().unwrap();
        let actual = convert(&[&quoted], backend).unwrap().validate().unwrap();
        assert_eq!(expected.fingerprint(), actual.fingerprint());
    }
}

#[cfg(feature = "postgres")]
#[test]
fn postgres_quoted_search_sources_use_decoded_field_ids() {
    use graphql_orm::graphql::orm::{
        SearchFieldDef, SearchIndexDef, SearchIndexStrategy, SearchJsonPathDef, SearchWeight,
    };

    static SEARCH: SearchIndexDef = SearchIndexDef {
        entity_name: "PostgresRecord",
        table_name: r#""records""#,
        primary_key: "id",
        index_name: "records_search",
        strategy: SearchIndexStrategy::PostgresTsvector,
        enabled: true,
        language: "english",
        tokenizer: "unicode61",
        min_token_len: 1,
        fallback_enabled: true,
        fields: &[SearchFieldDef {
            field_name: "title",
            column_name: r#""title""#,
            weight: SearchWeight::A,
            alias: None,
            policy: None,
        }],
        json_paths: &[SearchJsonPathDef {
            field_name: "details",
            column_name: r#""details""#,
            path: "$.summary",
            weight: SearchWeight::B,
            policy: None,
        }],
        relations: &[],
    };
    let mut metadata = PostgresRecord::metadata().clone();
    metadata.table_name = SEARCH.table_name;
    metadata.search = Some(&SEARCH);
    let schema =
        RuntimeSchema::from_static_entities_with_backend(&[&metadata], DatabaseBackend::Postgres)
            .unwrap()
            .validate()
            .unwrap();
    let search = schema.schema().collections[0].search.as_ref().unwrap();
    assert!(
        search
            .fields
            .iter()
            .any(|entry| entry.field.as_str() == "records.title" && entry.json_path.is_none())
    );
    assert!(
        search
            .fields
            .iter()
            .any(|entry| entry.field.as_str() == "records.details"
                && entry.json_path.as_deref() == Some("$.summary"))
    );
}

#[cfg(all(feature = "sqlite", feature = "_mssql"))]
#[derive(GraphQLSchemaEntity, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
#[graphql_entity(backend = "sqlite", table = "records", plural = "Records")]
struct SqliteRecord {
    #[primary_key]
    id: i64,
}

#[cfg(all(feature = "sqlite", feature = "_mssql"))]
#[derive(GraphQLSchemaEntity, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
#[graphql_entity(backend = "mssql", table = "records", plural = "Records")]
struct MssqlRecord {
    #[primary_key]
    id: i64,
}

#[cfg(all(feature = "sqlite", feature = "_mssql"))]
#[test]
fn mixed_build_converts_both_metadata_backends() {
    let mut mssql = MssqlRecord::metadata().clone();
    mssql.table_name = "[records]";
    for convert in [
        RuntimeSchema::from_static_entities_with_backend,
        RuntimeSchema::from_static_entities_for_repository_with_backend,
    ] {
        let sqlite = convert(&[SqliteRecord::metadata()], DatabaseBackend::Sqlite)
            .unwrap()
            .validate()
            .unwrap();
        let mssql = convert(&[&mssql], DatabaseBackend::Mssql)
            .unwrap()
            .validate()
            .unwrap();
        for schema in [&sqlite, &mssql] {
            let record = &schema.schema().collections[0];
            assert_eq!(record.id.as_str(), "records");
            assert_eq!(record.fields[0].id.as_str(), "records.id");
        }
        assert_eq!(
            sqlite.schema().repository_only,
            mssql.schema().repository_only
        );
    }
}
