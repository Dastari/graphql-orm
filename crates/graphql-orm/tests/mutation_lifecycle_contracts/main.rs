//! Mutation lifecycle hooks, related writes, and deferred cleanup.

#[cfg(all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql"))))]
#[allow(dead_code)]
#[path = "../support/owned_postgres.rs"]
mod owned_postgres;

mod lifecycle_cleanup_and_deferred;
mod lifecycle_hooks;
mod lifecycle_related_writes;
