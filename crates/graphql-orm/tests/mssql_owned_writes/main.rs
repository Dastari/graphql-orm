//! Owned SQL Server generated write and trigger contracts.
#![cfg(feature = "_mssql")]

#[path = "../support/owned_mssql.rs"]
mod owned_mssql;

#[cfg(not(any(feature = "sqlite", feature = "postgres")))]
#[path = "../support/create_receipt.rs"]
mod create_receipt;
#[cfg(not(any(feature = "sqlite", feature = "postgres")))]
mod external_receipt;
mod mssql_identity_writes;
mod mssql_restore_marker;
mod mssql_trigger_writes;
mod mssql_writes;
