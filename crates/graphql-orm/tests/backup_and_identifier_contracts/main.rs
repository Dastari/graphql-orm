//! Identifier length, keyword identifiers, runtime decimals, and link/composite backup contracts on SQLite and PostgreSQL.

mod identifier_length;
mod keyword_identifiers;
mod runtime_decimals;
mod runtime_link_backup;
mod static_composite_backup;

#[cfg(all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql"))))]
#[allow(dead_code)]
#[path = "../support/owned_postgres.rs"]
mod owned_postgres;
