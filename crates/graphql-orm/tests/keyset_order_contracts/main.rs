//! Keyset index ordering, cursor equality, and non-Option NULL decoding across backends.

#[cfg(all(feature = "_mssql", not(any(feature = "sqlite", feature = "postgres"))))]
#[allow(dead_code)]
#[path = "../support/owned_mssql.rs"]
mod owned_mssql;

#[cfg(all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql"))))]
#[allow(dead_code)]
#[path = "../support/owned_postgres.rs"]
mod owned_postgres;

mod keyset_cursor_equality;
#[allow(dead_code)]
mod keyset_index_order;
mod null_column_decode;
