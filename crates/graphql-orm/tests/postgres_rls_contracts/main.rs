//! PostgreSQL row-level security enforcement and drift validation contracts.

#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
#[allow(dead_code)]
#[path = "../support/owned_postgres.rs"]
mod owned_postgres;

mod postgres_rls;
mod postgres_rls_drift;
