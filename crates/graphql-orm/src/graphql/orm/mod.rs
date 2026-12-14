mod delete_effect_guard;
pub use delete_effect_guard::{DependentDeleteEffect, DependentDeleteGuard};
mod generated_filter;
mod generated_read;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
mod generated_transaction_keyset;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
#[doc(hidden)]
pub use generated_transaction_keyset::{__gom_transaction_keyset, GeneratedTransactionKeyset};
mod guarded_updates;
#[doc(hidden)]
pub use generated_filter::*;
#[doc(hidden)]
pub use generated_read::*;
#[doc(hidden)]
pub use guarded_updates::{
    __register_enum_text_table, __register_guarded_delete_table, __register_guarded_update_table,
    __register_sort_keyed_table,
};
pub(crate) use guarded_updates::{
    is_enum_text_table, is_guarded_delete_table, is_guarded_update_table, is_sort_keyed_table,
};
mod authorized_page;
pub use authorized_page::*;
mod authorized_pagination;
pub use authorized_pagination::*;
mod backend;
#[cfg(any(feature = "sqlite", feature = "postgres"))]
mod backup;
mod client_metadata;
pub use client_metadata::*;
mod core;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
mod default_equivalence;
mod dialect;
mod enum_text;
pub use enum_text::*;
mod execution;
mod lease;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
mod migrations;
#[cfg(feature = "_mssql")]
mod mssql_identifier_tables;
mod operation_metadata;
mod owned_foreign_keys;
mod owned_schema;
mod point_read;
mod policy_clock;
mod query;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
mod read_snapshot;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub use read_snapshot::ReadSnapshotContext;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub use read_snapshot::ensure_sql_write_allowed;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(crate) use read_snapshot::{SNAPSHOT_WRITE_REFUSED, ensure_write_allowed};
mod read_authorization;
mod resolver_catalog;
pub use resolver_catalog::*;
#[cfg(feature = "postgres")]
mod journal_key;
mod restore_marker;
mod rls;
mod root_fields;
mod root_sets;
mod runtime_backup;
mod runtime_decimal;
mod runtime_description;
mod runtime_format;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
mod runtime_key_read;
mod runtime_literal;
mod runtime_migration;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
mod runtime_mutation;
mod runtime_query;
mod runtime_record;
mod runtime_relation;
mod runtime_schema;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
mod runtime_search;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(crate) mod sqlite_write_lease;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
#[doc(hidden)]
pub use runtime_search::runtime_search_storage_ready;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub use runtime_search::{
    RuntimeSearchApplyOptions, RuntimeSearchBackfillOptions, RuntimeSearchBackfillProgress,
};
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
mod runtime_transaction;
mod scalar_policy;
mod schema_manager;
mod schema_module;
mod search;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
mod set_delete;
mod sort_keys;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub use set_delete::{SetDeleteEntity, SetDeleteModel};
#[cfg(any(feature = "sqlite", feature = "spatial"))]
#[doc(hidden)]
pub mod in_memory_filters;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(crate) mod repository_write;
#[cfg(feature = "spatial")]
/// Spatial predicate evaluation and GeoJSON helpers (requires the `spatial` feature).
pub mod spatial;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(crate) mod write_pipeline;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
mod write_targets;

pub use backend::*;
#[cfg(any(
    all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))),
    all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql")))
))]
pub(crate) use backup::begin_change_journal_transaction;
/// Multi-backend and MSSQL builds do not journal.
#[cfg(all(
    any(feature = "sqlite", feature = "postgres", feature = "_mssql"),
    not(any(
        all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))),
        all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql")))
    ))
))]
pub(crate) async fn begin_change_journal_transaction<B: WriteBackend>(
    _db: &crate::db::Database<B>,
    _tx: &mut B::Transaction<'_>,
) -> crate::Result<()> {
    Ok(())
}
pub use crate::temporal::CalendarDate;
#[cfg(any(feature = "sqlite", feature = "postgres"))]
pub use backup::*;
pub(crate) use core::encode_hex_lower;
pub use core::*;
pub use dialect::*;
pub use execution::*;
pub use lease::*;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub use migrations::*;
pub use operation_metadata::*;
pub use owned_schema::{IndexModel, IndexPredicateModel, OwnedSchemaModel, OwnedTableModel};
pub use point_read::*;
pub use policy_clock::*;
pub use query::*;
pub use read_authorization::*;
pub use restore_marker::{
    BackupRestoreExternallyManaged, RESTORE_MARKER_TABLE, RestoreInProgress,
    RestoreStateUnavailable, RestoreStateUnavailableReason,
};
pub use rls::*;
pub use root_fields::*;
pub use root_sets::*;
pub use runtime_backup::*;
#[cfg(feature = "runtime-graphql")]
pub(crate) use runtime_decimal::runtime_decimal_syntax;
pub use runtime_decimal::{
    MAX_RUNTIME_DECIMAL_TEXT_BYTES, RuntimeDecimalError, RuntimeDecimalProblem,
    canonical_runtime_decimal, parse_runtime_decimal, runtime_decimal_from_integer,
};
pub use runtime_format::*;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub use runtime_key_read::*;
pub use runtime_literal::*;
pub use runtime_migration::*;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub use runtime_mutation::*;
pub use runtime_query::*;
pub use runtime_record::*;
pub use runtime_relation::*;
pub use runtime_schema::*;
pub use scalar_policy::*;
pub use schema_manager::*;
pub use schema_module::*;
pub use search::*;
pub use sort_keys::*;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
#[doc(hidden)]
pub use write_pipeline::*;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
#[doc(hidden)]
pub use write_targets::*;

#[cfg(any(feature = "sqlite", feature = "postgres"))]
mod static_deletes;
#[cfg(any(feature = "sqlite", feature = "postgres"))]
pub use static_deletes::*;
