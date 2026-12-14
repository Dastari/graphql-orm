//! Composite mutations, upserts, nullable clears, mutation-context reads, and trusted internal writes.

#[cfg(all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql"))))]
#[allow(dead_code)]
#[path = "../support/owned_postgres.rs"]
mod owned_postgres;

mod composite_mutations;
mod generated_upserts;
mod mutation_context_reads;
mod nullable_update_clear;
mod trusted_internal_writes;
