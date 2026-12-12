#![deny(missing_docs)]

use super::metadata::{
    DeletePolicy, EntityMetadata, IndexMetadata, SearchIndexStrategy, SearchWeight,
    SpatialColumnDef,
};
use super::migration_types::{
    PlannedMigration, SchemaDiagnostic, SchemaDiagnosticSeverity, SchemaPolicy,
    SchemaValidationReport,
};
use super::schema_snapshot::{fnv1a64, stable_rls_schema_hash, stable_schema_model_hash};

#[derive(Clone, Debug, PartialEq)]
/// One column of a [`TableModel`] as the schema planner sees it.
pub struct ColumnModel {
    /// Physical column name.
    pub name: String,
    /// SQL type declared for the column.
    pub sql_type: String,
    /// Spatial metadata when the column stores a geometry.
    pub spatial: Option<SpatialColumnDef>,
    /// Whether the column accepts `NULL`.
    pub nullable: bool,
    /// Whether the column is part of the primary key.
    pub is_primary_key: bool,
    /// Whether the column carries its own single-column unique constraint.
    pub is_unique: bool,
    /// SQL default expression, if any.
    pub default: Option<String>,
}

/// One ordered source/target member of a physical foreign key.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ForeignKeyColumnPairModel {
    /// Source column on the table that owns the constraint.
    pub source_column: String,
    /// Referenced column on [`ForeignKeyModel::target_table`].
    pub target_column: String,
}

#[derive(Clone, Debug, PartialEq)]
/// A physical foreign key of a [`TableModel`].
pub struct ForeignKeyModel {
    /// Backend-observed physical constraint name.
    ///
    /// `None` requests the library's stable generated name. Names do not
    /// participate in semantic foreign-key equality: a legacy constraint with
    /// an equivalent ordered key remains adoptable, while its physical name is
    /// retained for any later drop.
    pub constraint_name: Option<String>,
    /// Complete ordered key pairing. The list must be non-empty.
    pub column_pairs: Vec<ForeignKeyColumnPairModel>,
    /// Referenced table.
    pub target_table: String,
    /// Whether the declaring relation is one-to-many. Copied from the entity relation; schema introspection reports `false`.
    pub is_multiple: bool,
    /// The key's delete behaviour.
    pub on_delete: DeletePolicy,
}

impl ForeignKeyModel {
    /// Construct a single-column physical foreign key.
    pub fn single(
        source_column: impl Into<String>,
        target_table: impl Into<String>,
        target_column: impl Into<String>,
        is_multiple: bool,
        on_delete: DeletePolicy,
    ) -> Self {
        Self {
            constraint_name: None,
            column_pairs: vec![ForeignKeyColumnPairModel {
                source_column: source_column.into(),
                target_column: target_column.into(),
            }],
            target_table: target_table.into(),
            is_multiple,
            on_delete,
        }
    }

    /// Source columns in physical constraint order.
    pub fn source_columns(&self) -> impl Iterator<Item = &str> {
        self.column_pairs
            .iter()
            .map(|pair| pair.source_column.as_str())
    }

    /// Referenced columns in physical constraint order.
    pub fn target_columns(&self) -> impl Iterator<Item = &str> {
        self.column_pairs
            .iter()
            .map(|pair| pair.target_column.as_str())
    }
}

#[derive(Clone, Debug, PartialEq)]
/// A local text field copied into a search document.
pub struct SearchFieldModel {
    /// Rust field name on the entity.
    pub field_name: String,
    /// Database column name.
    pub column_name: String,
    /// Weight of the field inside the search document.
    pub weight: SearchWeight,
    /// Logical label for diagnostics.
    pub alias: Option<String>,
    /// Policy key required to read this source field.
    pub policy: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
/// A JSON path extracted from a local JSON field into a search document.
pub struct SearchJsonPathModel {
    /// Rust field name on the entity.
    pub field_name: String,
    /// Database column name.
    pub column_name: String,
    /// Portable JSON path, such as `$.tags[*].label`.
    pub path: String,
    /// Weight of the path inside the search document.
    pub weight: SearchWeight,
    /// Policy key required to read this source field.
    pub policy: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
/// Fields of a related entity copied into the parent's search document.
pub struct SearchRelationFieldModel {
    /// Relation field on the source entity.
    pub relation_field: String,
    /// Target entity type name.
    pub target_type: String,
    /// Target Rust field names included in the document.
    pub fields: Vec<String>,
    /// Weight assigned to all copied target fields.
    pub weight: SearchWeight,
    /// Maximum related rows included for a multi-value relation.
    pub max_items: usize,
    /// Policy key required to read the protected target fields.
    pub policy: Option<String>,
}

/// Search index representation in a structured schema model.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchIndexModel {
    /// Physical index or table name.
    pub name: String,
    /// Table of the searched entity.
    pub table_name: String,
    /// Rust entity type name.
    pub entity_name: String,
    /// Primary-key column that joins search rows back to entities.
    pub primary_key: String,
    /// Physical storage strategy.
    pub strategy: SearchIndexStrategy,
    /// Backend search language or configuration, such as `english`.
    pub language: String,
    /// SQLite FTS tokenizer, such as `unicode61`.
    pub tokenizer: String,
    /// Minimum token length used by fallback tokenization.
    pub min_token_len: usize,
    /// Whether fallback scoring may be used when native search fails.
    pub fallback_enabled: bool,
    /// Local searchable fields.
    pub fields: Vec<SearchFieldModel>,
    /// Local JSON paths copied into the document.
    pub json_paths: Vec<SearchJsonPathModel>,
    /// Related fields copied into the document.
    pub relations: Vec<SearchRelationFieldModel>,
    /// The index records `building`/`ready` readiness in its metadata row and
    /// is searchable only once ready. Runtime collections track readiness;
    /// static entities do not.
    pub readiness_tracked: bool,
}

#[derive(Clone, Debug, PartialEq)]
/// One table of a [`SchemaModel`]: columns, keys, indexes, constraints and search.
pub struct TableModel {
    /// Rust entity type name.
    pub entity_name: String,
    /// Physical table name.
    pub table_name: String,
    /// Compatibility accessor for the first primary-key column.
    pub primary_key: String,
    /// All primary-key columns in declaration order.
    pub primary_keys: Vec<String>,
    /// Default ordering clause of the entity.
    pub default_sort: String,
    /// Columns in declaration order.
    pub columns: Vec<ColumnModel>,
    /// Declared indexes.
    pub indexes: Vec<IndexMetadata>,
    /// Ordered column lists of declared composite unique indexes.
    pub composite_unique_indexes: Vec<Vec<String>>,
    /// Physical foreign keys.
    pub foreign_keys: Vec<ForeignKeyModel>,
    /// Search indexes.
    pub search_indexes: Vec<SearchIndexModel>,
    /// Whether generated mutations are restricted to appends.
    pub append_only: bool,
    /// Whether generated append-only enforcement admits the exact ORM
    /// transaction-local bounded-retention context.
    pub retention_purge: bool,
    /// Declared table check constraints.
    pub check_constraints: Vec<CheckConstraintModel>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
/// A declared table check constraint with static text, as emitted by the derive.
///
/// The expression is written into DDL as given, so it must be trusted static text.
pub struct CheckConstraintDef {
    /// Constraint name.
    pub name: &'static str,
    /// SQL boolean expression.
    pub expression: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
/// A table check constraint in an owned schema model.
pub struct CheckConstraintModel {
    /// Constraint name.
    pub name: String,
    /// SQL boolean expression, written into DDL as given.
    pub expression: String,
}

impl TableModel {
    /// The primary-key columns in order: the `primary_keys` field as declared, or the single
    /// `primary_key` column when that list is empty.
    pub fn primary_keys(&self) -> &[String] {
        if self.primary_keys.is_empty() {
            std::slice::from_ref(&self.primary_key)
        } else {
            &self.primary_keys
        }
    }
}

fn sanitize_generated_index_part(value: &str) -> String {
    let mut sanitized = String::new();
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() {
            sanitized.push(ch.to_ascii_lowercase());
        } else if ch == '_' || !sanitized.ends_with('_') {
            sanitized.push('_');
        }
    }
    let sanitized = sanitized.trim_matches('_');
    if sanitized.is_empty() {
        "column".to_string()
    } else {
        sanitized.to_string()
    }
}

pub(in super::super) fn generated_index_name(table_name: &str, columns: &[&str]) -> String {
    let column_part = columns
        .iter()
        .map(|column| sanitize_generated_index_part(column))
        .collect::<Vec<_>>()
        .join("_");
    let full = format!(
        "idx_{}_{}",
        sanitize_generated_index_part(table_name),
        column_part
    );
    if full.len() <= 63 {
        return full;
    }

    let hash = format!("{:016x}", fnv1a64(full.as_bytes()));
    let mut prefix_len = 63usize.saturating_sub(hash.len() + 1);
    // Sanitized parts are ASCII today; keep the slice on a character boundary
    // regardless, matching the macro's generated-name bounding.
    while !full.is_char_boundary(prefix_len) {
        prefix_len -= 1;
    }
    format!("{}_{}", &full[..prefix_len], hash)
}

#[derive(Clone, Debug, PartialEq)]
/// The tables and database extensions that a schema contains.
pub struct SchemaModel {
    /// Database extensions the schema requires.
    pub extensions: Vec<String>,
    /// The tables.
    pub tables: Vec<TableModel>,
}

impl SchemaModel {
    /// A stable fingerprint of the model; see [`stable_schema_model_hash`].
    pub fn stable_hash(&self) -> String {
        stable_schema_model_hash(self)
    }

    /// Validate backend-neutral physical constraints before migration planning.
    ///
    /// This rejects malformed index direction metadata and foreign keys whose
    /// ordered source/target members are missing, type-incompatible, duplicate,
    /// or not backed by an exact target primary/unique key.
    pub fn validate_physical_contract(&self) -> crate::Result<()> {
        super::super::owned_schema::SchemaRef::from(self).validate_physical_contract()
    }
}

/// Database operation covered by a generated PostgreSQL RLS policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RlsOperation {
    /// `FOR SELECT USING (...)`.
    Select,
    /// `FOR INSERT WITH CHECK (...)`.
    Insert,
    /// `FOR UPDATE USING (...) WITH CHECK (...)`.
    Update,
    /// `FOR DELETE USING (...)`.
    Delete,
}

impl RlsOperation {
    /// Lowercase operation name used in deterministic generated policy names.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Select => "select",
            Self::Insert => "insert",
            Self::Update => "update",
            Self::Delete => "delete",
        }
    }

    /// Uppercase SQL action name reported by PostgreSQL policy introspection.
    pub const fn sql_action(self) -> &'static str {
        match self {
            Self::Select => "SELECT",
            Self::Insert => "INSERT",
            Self::Update => "UPDATE",
            Self::Delete => "DELETE",
        }
    }
}

/// Row-level security configuration for one operation on one entity.
///
/// Generated metadata uses either a custom predicate or a conservative
/// predicate built from scope, tenant column, and owner column. A policy with no
/// predicate and no generated fields intentionally emits no PostgreSQL policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RlsOperationPolicy {
    /// Operation this policy applies to.
    pub operation: RlsOperation,
    /// Custom SQL predicate used exactly as provided.
    pub predicate: Option<&'static str>,
    /// Exact scope checked with `graphql_orm.has_scope(...)`.
    pub scope: Option<&'static str>,
    /// Database column compared with `graphql_orm.current_tenant_id()`.
    pub tenant_column: Option<&'static str>,
    /// Database column compared with `graphql_orm.current_user_id()`.
    pub owner_column: Option<&'static str>,
}

impl RlsOperationPolicy {
    /// Create a policy backed by an exact custom SQL predicate.
    pub const fn custom(operation: RlsOperation, predicate: &'static str) -> Self {
        Self {
            operation,
            predicate: Some(predicate),
            scope: None,
            tenant_column: None,
            owner_column: None,
        }
    }

    /// Create a policy whose predicate is generated from configured fields.
    pub const fn generated(
        operation: RlsOperation,
        scope: Option<&'static str>,
        tenant_column: Option<&'static str>,
        owner_column: Option<&'static str>,
    ) -> Self {
        Self {
            operation,
            predicate: None,
            scope,
            tenant_column,
            owner_column,
        }
    }
}

/// Generated RLS metadata for one entity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RlsEntityMetadata {
    /// Rust entity name.
    pub entity_name: &'static str,
    /// Quoted database table path used in generated SQL.
    pub table_name: &'static str,
    /// Whether to emit `FORCE ROW LEVEL SECURITY`.
    pub force: bool,
    /// Operation policies for this table.
    pub policies: &'static [RlsOperationPolicy],
}

/// Collection of all generated RLS metadata in a schema root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RlsSchemaModel {
    /// Entity-level RLS metadata.
    pub entities: Vec<RlsEntityMetadata>,
}

impl RlsSchemaModel {
    /// Build an RLS model from generated optional entity metadata.
    pub fn from_entities(entities: &[Option<&'static RlsEntityMetadata>]) -> Self {
        Self {
            entities: entities
                .iter()
                .filter_map(|entity| (*entity).cloned())
                .collect(),
        }
    }

    /// Stable hash of the RLS target for planning and history metadata.
    pub fn stable_hash(&self) -> String {
        stable_rls_schema_hash(self)
    }
}

/// Full desired database target for schema management.
///
/// This extends table schema metadata with optional PostgreSQL RLS metadata.
/// `schema_roots!` generates a `graphql_orm_schema_target()` helper returning
/// this type.
#[derive(Clone, Debug, PartialEq)]
pub struct SchemaTarget {
    /// Desired tables, columns, indexes, constraints, and extensions.
    pub schema: SchemaModel,
    /// Desired PostgreSQL RLS state.
    pub rls: RlsSchemaModel,
}

impl SchemaTarget {
    /// Build a full schema target from generated entity metadata.
    pub fn from_entities(
        entities: &[&EntityMetadata],
        rls_entities: &[Option<&'static RlsEntityMetadata>],
    ) -> Self {
        Self {
            schema: SchemaModel::from_entities(entities),
            rls: RlsSchemaModel::from_entities(rls_entities),
        }
    }

    /// Stable hash covering both table schema and RLS metadata.
    pub fn stable_hash(&self) -> String {
        let canonical = format!(
            "schema:{}\nrls:{}\n",
            self.schema.stable_hash(),
            self.rls.stable_hash()
        );
        format!("{:016x}", fnv1a64(canonical.as_bytes()))
    }
}

/// Planned RLS SQL statements for a full schema target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RlsPolicyPlan {
    /// Backend name used when the plan was produced.
    pub backend: &'static str,
    /// Stable hash of the target RLS model.
    pub target_rls_hash: String,
    /// Deterministic SQL statements for helper functions, RLS flags, and policies.
    pub statements: Vec<String>,
}

/// Planned table migration plus RLS SQL for a [`SchemaTarget`].
#[derive(Clone, Debug, PartialEq)]
pub struct PlannedSchemaTarget {
    /// Migration version identifier.
    pub version: String,
    /// Human-readable migration description.
    pub description: String,
    /// Backend name used when the plan was produced.
    pub backend: &'static str,
    /// Stable hash of the introspected source table schema, when available.
    pub source_schema_hash: Option<String>,
    /// Stable hash of the target table schema.
    pub target_schema_hash: String,
    /// Stable hash of the full target, including RLS.
    pub target_hash: String,
    /// Stable hash of rendered table and RLS statements.
    pub plan_hash: String,
    /// Table migration plan.
    pub migration: PlannedMigration,
    /// RLS policy plan.
    pub rls: RlsPolicyPlan,
    /// Combined table migration and RLS statements in execution order.
    pub statements: Vec<String>,
}

/// Validation report for a full schema target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaTargetValidationReport {
    /// Backend name used for validation.
    pub backend: &'static str,
    /// Runtime schema policy used for validation.
    pub policy: SchemaPolicy,
    /// Table-schema validation report.
    pub schema: SchemaValidationReport,
    /// RLS-specific diagnostics.
    pub rls_diagnostics: Vec<SchemaDiagnostic>,
}

impl SchemaTargetValidationReport {
    /// Return true when table or RLS diagnostics include an error.
    pub fn has_errors(&self) -> bool {
        self.schema.has_errors()
            || self
                .rls_diagnostics
                .iter()
                .any(|diagnostic| diagnostic.severity == SchemaDiagnosticSeverity::Error)
    }
}
