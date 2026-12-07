//! SQLite mutation lifecycle, retention purge, error buffer, and subscription provenance/diagnostics contracts.

mod poisoned_error_buffer;
mod retention_purge;
mod standalone_create_lifetime;
mod subscription_diagnostics;
mod subscription_relation_tuples;
