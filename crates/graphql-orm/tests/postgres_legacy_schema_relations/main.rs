//! Join/recursive relations, JSON and UUID fields, renamed columns, and schema-only entities.

#[cfg(all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql"))))]
#[allow(dead_code)]
#[path = "../support/owned_postgres.rs"]
mod owned_postgres;

mod bidirectional_join_relations;
mod json_fields;
mod recursive_relations;
mod renamed_columns;
mod schema_only_entity;
mod uuid_contract;
