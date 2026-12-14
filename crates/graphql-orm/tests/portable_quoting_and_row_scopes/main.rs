//! Portable SQL identifier quoting properties, schema-qualified predicates, and row-scope isolation.

#[cfg(all(feature = "_mssql", not(any(feature = "sqlite", feature = "postgres"))))]
#[allow(dead_code)]
#[path = "../support/owned_mssql.rs"]
mod owned_mssql;

#[cfg(all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql"))))]
#[allow(dead_code)]
#[path = "../support/owned_postgres.rs"]
mod owned_postgres;

mod identifier_quoting_properties;
mod qualified_read_predicates;
mod read_predicate_row_scopes;
