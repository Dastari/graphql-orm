//! Write-pipeline contracts for nested create, upsert, dependent-delete seal, and SQLite change-journal sensitive keys.

mod nested_create_write_pipeline;
mod sqlite_change_journal_sensitive_keys;
mod upsert_write_pipeline;
mod write_pipeline_seal;

#[cfg(all(feature = "_mssql", not(any(feature = "sqlite", feature = "postgres"))))]
#[allow(dead_code)]
#[path = "../support/owned_mssql.rs"]
mod owned_mssql;

#[cfg(all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql"))))]
#[allow(dead_code)]
#[path = "../support/owned_postgres.rs"]
mod owned_postgres;
