#[cfg(any(feature = "sqlite", feature = "postgres"))]
mod catalog_shared;
mod diff;
#[cfg(feature = "_mssql")]
mod mssql;
mod plan;
#[cfg(feature = "postgres")]
mod postgres;
mod preflight;
mod render;
#[cfg(feature = "sqlite")]
mod sqlite;
#[cfg(test)]
mod tests;

#[cfg(feature = "sqlite")]
#[path = "../sqlite_unique_rebuild.rs"]
pub(super) mod sqlite_unique_rebuild;

#[cfg(all(test, feature = "postgres"))]
#[allow(dead_code)]
#[path = "../../../../tests/support/owned_postgres.rs"]
pub(super) mod owned_postgres_support;

use super::IntrospectionBackend;
use super::core::SchemaModel;
pub(super) use super::default_equivalence::DefaultEquivalence;
#[cfg(feature = "sqlite")]
use super::dialect::DatabaseBackend;
use super::query::PoolProvider;

pub(crate) use diff::canonical_check_tokens;
#[cfg(any(feature = "sqlite", feature = "owned-planning-replay"))]
pub(super) use diff::diff_schema_views_with;
#[cfg(feature = "sqlite")]
use diff::unique_identifier;
pub(super) use diff::{column_changed_with, opaque_index_mismatch_message, schema_after_stage};
pub use diff::{diff_schema_models, diff_schema_models_for_backend};

pub use preflight::{TableIdentifierConflict, UniqueIndexDuplicates};
pub(super) use preflight::{
    mssql_column_types_match, postgres_alter_metadata_supported, postgres_overlong_identifier,
    postgres_types_equivalent, search_helper_collision, search_helper_collision_among,
    search_helper_taken, table_identifier_conflict, unique_index_duplicates,
    validate_migration_step_capabilities,
};

#[cfg(feature = "owned-planning-replay")]
pub(super) use render::AppendOnlyRendering;
#[cfg(feature = "sqlite")]
pub(super) use render::SQLITE_ENSURE_RETENTION_CONTEXT_SQL;
#[cfg(feature = "sqlite")]
use render::SQLITE_UNIQUE_REBUILD_PREFIX;
#[cfg(feature = "sqlite")]
pub(super) use render::append_only_name;
pub(crate) use render::search_index_config_json;
pub use render::{InvalidMssqlIndexPredicate, render_migration_step, try_render_migration_step};
pub(super) use render::{
    SQLITE_TABLE_REBUILD_PREFIX, SQLITE_TEXT_PRIMARY_KEY_REBUILD_PREFIX, migration_step_table_name,
};

#[cfg(feature = "owned-planning-replay")]
pub(super) use plan::render_owned_plan_steps;
pub use plan::{
    build_migration_plan, classify_migration_step, classify_migration_steps, migration_filename,
    render_migration_file, try_build_migration_plan, write_migration_file,
};
pub(super) use plan::{
    build_migration_plan_views_with, build_migration_plan_views_with_settings,
    classify_migration_step_context, classify_migration_steps_for_backend,
    try_build_migration_plan_with_settings,
};

#[cfg(any(feature = "sqlite", feature = "postgres"))]
pub(super) use catalog_shared::parse_closed_set_index_predicate;

#[cfg(feature = "sqlite")]
pub use sqlite::introspect_sqlite_schema;
#[cfg(feature = "sqlite")]
pub(super) use sqlite::{
    apply_sqlite_append_only_drop, check_sqlite_append_only_outcome,
    introspect_owned_sqlite_connection, introspect_owned_sqlite_connection_with_internal,
    introspect_owned_sqlite_schema, sqlite_append_only_trigger_matches,
    sqlite_retention_context_is_valid, sqlite_retention_delete_trigger_matches,
};

#[cfg(feature = "postgres")]
pub use postgres::introspect_postgres_schema;
#[cfg(feature = "postgres")]
pub(super) use postgres::{
    POSTGRES_INDEX_HAS_UNMODELED_KEY_OPTIONS, POSTGRES_INDEX_USES_ONLY_CATALOG_OBJECTS,
    introspect_owned_postgres_connection, introspect_owned_postgres_connection_including,
    introspect_owned_postgres_connection_with_internal, introspect_owned_postgres_schema,
};

#[cfg(feature = "_mssql")]
pub use mssql::introspect_mssql_schema;

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
fn is_internal_graphql_orm_table(table_name: &str) -> bool {
    table_name.starts_with("__graphql_orm_") || table_name == "spatial_ref_sys"
}

/// Read the live schema behind `provider` into a [`SchemaModel`] through the
/// backend `B`. Tables the ORM owns (names starting with `__graphql_orm_`) and
/// `spatial_ref_sys` are left out, as is each backend's own system catalog.
/// Propagates the database error if reading the catalog fails.
pub async fn introspect_schema<B, P>(provider: &P) -> crate::Result<SchemaModel>
where
    B: IntrospectionBackend,
    P: PoolProvider<B>,
{
    B::introspect_schema(provider.pool()).await
}

#[cfg(any(feature = "postgres", feature = "_mssql"))]
fn classify_postgres_unique_constraints(
    mut members: Vec<(String, String, i64)>,
) -> (std::collections::HashSet<String>, Vec<Vec<String>>) {
    members.sort_by(|left, right| (&left.0, left.2).cmp(&(&right.0, right.2)));
    let mut grouped = std::collections::BTreeMap::<String, Vec<String>>::new();
    for (constraint, column, _) in members {
        grouped.entry(constraint).or_default().push(column);
    }
    let mut single_columns = std::collections::HashSet::new();
    let mut composite = Vec::new();
    for columns in grouped.into_values() {
        if let [column] = columns.as_slice() {
            single_columns.insert(column.clone());
        } else if columns.len() > 1 {
            composite.push(columns);
        }
    }
    (single_columns, composite)
}
