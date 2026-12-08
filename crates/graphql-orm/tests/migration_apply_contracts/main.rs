//! Migration application and legacy history on SQLite and PostgreSQL.

mod legacy_migration_history;
mod migration_apply;

#[cfg(all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql"))))]
#[path = "../support/owned_postgres.rs"]
mod owned_postgres;
