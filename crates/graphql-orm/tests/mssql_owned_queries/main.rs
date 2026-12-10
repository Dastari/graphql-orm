//! Owned SQL Server query, decoding, and backend correctness contracts.
#![cfg(feature = "_mssql")]

#[path = "../support/owned_mssql.rs"]
mod owned_mssql;

mod exact_string_filters;
mod mssql_correctness;
mod mssql_integration;
mod typed_parameters;

mod temporal_writes;

mod temporal_review;
