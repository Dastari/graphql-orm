//! Owned SQL Server generated write and trigger contracts.
#![cfg(feature = "_mssql")]

#[path = "../support/owned_mssql.rs"]
mod owned_mssql;

mod mssql_identity_writes;
mod mssql_restore_marker;
mod mssql_trigger_writes;
mod mssql_writes;
