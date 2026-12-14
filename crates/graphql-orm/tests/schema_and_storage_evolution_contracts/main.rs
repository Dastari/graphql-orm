//! Schema roots, NodeId complex objects, SQLite INTEGER-to-REAL live rebuilds, and DateTime/self-cycle backup contracts.

mod backup_date_time_and_self_cycles;
mod node_id_complex_object;
mod schema_roots_large_schema;
mod sqlite_integer_to_real_rebuild;
mod sqlite_restore_locking;

#[cfg(all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql"))))]
#[allow(dead_code)]
#[path = "../support/owned_postgres.rs"]
mod owned_postgres;
