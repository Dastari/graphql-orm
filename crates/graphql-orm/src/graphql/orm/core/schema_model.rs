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
pub struct ColumnModel {
    pub name: String,
    pub sql_type: String,
    pub spatial: Option<SpatialColumnDef>,
    pub nullable: bool,
    pub is_primary_key: bool,
    pub is_unique: bool,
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
    pub target_table: String,
    pub is_multiple: bool,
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
pub struct SearchFieldModel {
    pub field_name: String,
    pub column_name: String,
    pub weight: SearchWeight,
    pub alias: Option<String>,
    pub policy: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchJsonPathModel {
    pub field_name: String,
    pub column_name: String,
    pub path: String,
    pub weight: SearchWeight,
    pub policy: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchRelationFieldModel {
    pub relation_field: String,
    pub target_type: String,
    pub fields: Vec<String>,
    pub weight: SearchWeight,
    pub max_items: usize,
    pub policy: Option<String>,
}

/// Search index representation in a structured schema model.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchIndexModel {
    pub name: String,
    pub table_name: String,
    pub entity_name: String,
    pub primary_key: String,
    pub strategy: SearchIndexStrategy,
    pub language: String,
    pub tokenizer: String,
    pub min_token_len: usize,
    pub fallback_enabled: bool,
    pub fields: Vec<SearchFieldModel>,
    pub json_paths: Vec<SearchJsonPathModel>,
    pub relations: Vec<SearchRelationFieldModel>,
    /// The index records `building`/`ready` readiness in its metadata row and
    /// is searchable only once ready. Runtime collections track readiness;
    /// static entities do not.
    pub readiness_tracked: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TableModel {
    pub entity_name: String,
    pub table_name: String,
    /// Compatibility accessor for the first primary-key column.
    pub primary_key: String,
    /// All primary-key columns in declaration order.
    pub primary_keys: Vec<String>,
    pub default_sort: String,
    pub columns: Vec<ColumnModel>,
    pub indexes: Vec<IndexMetadata>,
    pub composite_unique_indexes: Vec<Vec<String>>,
    pub foreign_keys: Vec<ForeignKeyModel>,
    pub search_indexes: Vec<SearchIndexModel>,
    pub append_only: bool,
    /// Whether generated append-only enforcement admits the exact ORM
    /// transaction-local bounded-retention context.
    pub retention_purge: bool,
    pub check_constraints: Vec<CheckConstraintModel>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CheckConstraintDef {
    pub name: &'static str,
    pub expression: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CheckConstraintModel {
    pub name: String,
    pub expression: String,
}

impl TableModel {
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
pub struct SchemaModel {
    pub extensions: Vec<String>,
    pub tables: Vec<TableModel>,
}

impl SchemaModel {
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
