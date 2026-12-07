//! Read authority, loader authorization partitions, runtime relation filters, and runtime static readability contracts.

mod authorization_partitions;
mod referenced_field_read_authority;
mod runtime_relation_filters;
mod runtime_static_readability;

#[cfg(feature = "postgres")]
#[allow(dead_code)]
#[path = "../support/owned_postgres.rs"]
mod owned_postgres;
