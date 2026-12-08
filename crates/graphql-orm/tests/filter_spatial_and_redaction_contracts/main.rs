//! Derived scalar filters, spatial SQLite predicates/bounded writes, and sensitive hook redaction contracts.

mod derived_scalar_filters;
mod sensitive_hook_redaction;
mod spatial_sqlite;

#[cfg(all(feature = "_mssql", not(any(feature = "sqlite", feature = "postgres"))))]
#[allow(dead_code)]
#[path = "../support/owned_mssql.rs"]
mod owned_mssql;

#[cfg(all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql"))))]
#[allow(dead_code)]
#[path = "../support/owned_postgres.rs"]
mod owned_postgres;
