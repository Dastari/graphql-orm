// This test exercises `#[backend_selected_graphql_entity(...)]` for whichever
// single backend feature is active on `graphql-orm` (`sqlite`, `postgres`,
// `mssql`, or `mssql-rustls`). Multi-backend coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]

use graphql_orm::prelude::*;

/// Entity selecting its SQL Server branch via the shared internal `_mssql`
/// feature so both `mssql` (native TLS) and `mssql-rustls` (rustls) compile.
#[backend_selected_graphql_entity(
    mssql_feature = "_mssql",
    table = "backend_selected_records",
    plural = "BackendSelectedRecords",
    default_sort = "id ASC",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize,
)]
pub struct BackendSelectedRecord {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    pub label: String,
}

/// Entity omitting `mssql_feature` to verify the default `"mssql"` cfg remains
/// backwards-compatible for single-feature SQL Server consumers.
#[cfg(not(feature = "mssql-rustls"))]
#[backend_selected_graphql_entity(
    table = "default_backend_selected_records",
    plural = "DefaultBackendSelectedRecords",
    default_sort = "id ASC",
    mssql(schema_policy = "external_writable")
)]
#[derive(
    GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize,
)]
pub struct DefaultBackendSelectedRecord {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
}

#[test]
fn custom_mssql_feature_selects_active_backend() {
    let metadata = BackendSelectedRecord::metadata();
    #[cfg(feature = "_mssql")]
    {
        assert_eq!(metadata.table_name, "[backend_selected_records]");
        assert_eq!(metadata.schema_policy, Some(SchemaPolicy::ExternalWritable));
    }
    #[cfg(not(feature = "_mssql"))]
    {
        assert_eq!(metadata.table_name, "backend_selected_records");
        assert_eq!(metadata.schema_policy, None);
    }
}

#[cfg(not(feature = "mssql-rustls"))]
#[test]
fn omitted_mssql_feature_keeps_default_mssql_selection() {
    let metadata = DefaultBackendSelectedRecord::metadata();
    #[cfg(feature = "mssql")]
    {
        assert_eq!(metadata.table_name, "[default_backend_selected_records]");
        assert_eq!(metadata.schema_policy, Some(SchemaPolicy::ExternalWritable));
    }
    #[cfg(not(feature = "mssql"))]
    {
        assert_eq!(metadata.table_name, "default_backend_selected_records");
        assert_eq!(metadata.schema_policy, None);
    }
}
