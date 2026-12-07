use super::super::dialect::DatabaseBackend;
use super::metadata::IndexMetadata;
use super::schema_model::{
    CheckConstraintModel, ColumnModel, ForeignKeyModel, SearchIndexModel, TableModel,
};

#[derive(Clone, Debug, PartialEq)]
#[allow(
    clippy::large_enum_variant,
    reason = "maintain the public migration step variant payloads"
)]
pub enum MigrationStep {
    EnableExtension {
        name: String,
    },
    CreateTable(TableModel),
    DropTable {
        table_name: String,
    },
    AddColumn {
        table_name: String,
        column: ColumnModel,
    },
    DropColumn {
        table_name: String,
        column_name: String,
    },
    AlterColumn {
        table_name: String,
        before: ColumnModel,
        after: ColumnModel,
    },
    CreateIndex {
        table_name: String,
        index: IndexMetadata,
    },
    DropIndex {
        table_name: String,
        index_name: String,
    },
    CreateSearchIndex {
        table_name: String,
        index: SearchIndexModel,
    },
    DropSearchIndex {
        table_name: String,
        index_name: String,
    },
    AlterSearchIndex {
        table_name: String,
        before: SearchIndexModel,
        after: SearchIndexModel,
    },
    AddForeignKey {
        table_name: String,
        foreign_key: ForeignKeyModel,
    },
    DropForeignKey {
        table_name: String,
        foreign_key: ForeignKeyModel,
    },
    SetAppendOnly {
        /// Managed physical table whose enforcement contract changes.
        table_name: String,
        /// Whether append-only enforcement is enabled after this step.
        enabled: bool,
        /// Whether enforcement admits exact ORM bounded-retention context.
        retention_purge: bool,
    },
    SetCompositeUniques {
        table_name: String,
        before: Vec<Vec<String>>,
        after: Vec<Vec<String>>,
    },
    SetCheckConstraints {
        table_name: String,
        before: Vec<CheckConstraintModel>,
        after: Vec<CheckConstraintModel>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct SchemaDiff {
    pub steps: Vec<MigrationStep>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MigrationPlan {
    pub backend: DatabaseBackend,
    pub steps: Vec<MigrationStep>,
    pub statements: Vec<String>,
}

/// Runtime schema ownership and safety policy.
///
/// Backend features compile database support. `SchemaPolicy` decides which
/// schema-management operations and generated write paths are allowed for a
/// concrete [`crate::db::Database`] value.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SchemaPolicy {
    /// Existing database is the source of truth; query and validation only.
    ExternalReadOnly,
    /// Existing database is the source of truth; entity writes may run, schema application may not.
    ExternalWritable,
    /// Compare metadata to the live schema without planning or applying changes.
    ValidateOnly,
    /// Validate and build migration plans without applying them.
    PlanOnly,
    /// Rust entity metadata is the source of truth; explicit application is allowed.
    Managed,
}

impl SchemaPolicy {
    pub const fn allows_entity_writes(self) -> bool {
        !matches!(self, Self::ExternalReadOnly)
    }

    pub const fn allows_validation(self) -> bool {
        true
    }

    pub const fn allows_planning(self) -> bool {
        matches!(
            self,
            Self::ExternalWritable | Self::PlanOnly | Self::Managed
        )
    }

    pub const fn allows_application(self) -> bool {
        matches!(self, Self::Managed)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExternalReadOnly => "external_read_only",
            Self::ExternalWritable => "external_writable",
            Self::ValidateOnly => "validate_only",
            Self::PlanOnly => "plan_only",
            Self::Managed => "managed",
        }
    }
}

impl std::fmt::Display for SchemaPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for SchemaPolicy {
    type Err = sqlx::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "external_read_only" => Ok(Self::ExternalReadOnly),
            "external_writable" => Ok(Self::ExternalWritable),
            "validate_only" => Ok(Self::ValidateOnly),
            "plan_only" => Ok(Self::PlanOnly),
            "managed" => Ok(Self::Managed),
            other => Err(sqlx::Error::Protocol(format!(
                "Unknown graphql-orm schema policy: {other}"
            ))),
        }
    }
}

/// Safety switches for explicit migration application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyOptions {
    /// Permit steps classified as [`MigrationRisk::Destructive`].
    pub allow_destructive: bool,
    /// Reject any step that is not classified as [`MigrationRisk::Additive`].
    ///
    /// This is useful for service startup paths that may create missing ORM
    /// tables/indexes but must not alter or rebuild existing structures.
    pub additive_only: bool,
    /// Validate the live schema against the expected ABI baseline before upgrades.
    pub require_clean_schema: bool,
    /// Produce an application report without executing migration SQL.
    pub dry_run: bool,
    /// Optional source schema hash that must match the planned baseline.
    pub expected_current_schema_hash: Option<String>,
    /// Record successful application in `__graphql_orm_migrations`.
    pub record_history: bool,
}

impl Default for ApplyOptions {
    fn default() -> Self {
        Self {
            allow_destructive: false,
            additive_only: false,
            require_clean_schema: true,
            dry_run: false,
            expected_current_schema_hash: None,
            record_history: true,
        }
    }
}

/// Options that affect how migration plans are built.
///
/// The default is [`PlanOptions::managed_tables_only`]: a plan never drops a
/// live table merely because the target schema does not declare it. The ORM
/// keeps no record of which tables it created, so an undeclared table may
/// belong to the host or to another application in a shared database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlanOptions {
    /// Ignore live tables that are not present in the target schema.
    ///
    /// `true` by default. With `false`, every live table the target does not
    /// declare is treated as drift and a `DROP TABLE` is planned for it,
    /// whoever created it.
    pub ignore_unmanaged_tables: bool,
}

impl PlanOptions {
    /// Plan against the full current and target schemas: every live table the
    /// target does not declare gets a destructive `DropTable` step.
    ///
    /// This is an explicit statement that the ORM owns every table the
    /// introspected schema reports. Use it to remove a table whose entity was
    /// deleted, in a database (or PostgreSQL schema) that holds no tables of
    /// the host's own. Applying the drops still needs
    /// [`ApplyOptions::allow_destructive`].
    pub const fn strict() -> Self {
        Self {
            ignore_unmanaged_tables: false,
        }
    }

    /// Plan only tables present in the target schema and ignore unrelated
    /// live tables. This is the default.
    pub const fn managed_tables_only() -> Self {
        Self {
            ignore_unmanaged_tables: true,
        }
    }
}

impl Default for PlanOptions {
    fn default() -> Self {
        Self::managed_tables_only()
    }
}

/// Scoped allowlist of reviewed `(table_name, index_name)` opaque catalog
/// indexes (such as legacy partial indexes sharing a declared ORM index name)
/// that migration planning may replace with `DropIndex` + `CreateIndex`.
///
/// By default the allowlist is empty and every conflicting opaque catalog index
/// fails closed during planning. Pass a populated `OpaqueIndexReplacements` to
/// [`SchemaManager::plan_migration_to_entities_with_replacements`](super::super::SchemaManager::plan_migration_to_entities_with_replacements),
/// [`SchemaManager::plan_migration_with_options_and_replacements`](super::super::SchemaManager::plan_migration_with_options_and_replacements),
/// [`SchemaManager::plan_schema_target_with_replacements`](super::super::SchemaManager::plan_schema_target_with_replacements), or
/// [`SchemaManager::plan_owned_migration_with_replacements`](super::super::SchemaManager::plan_owned_migration_with_replacements) to opt into
/// replacing specific reviewed indexes.
///
/// Replacement steps remain [`MigrationRisk::Destructive`] and still require
/// [`ApplyOptions::allow_destructive`] at apply time. Any conflicting opaque
/// index not present in this allowlist continues to fail closed.
#[non_exhaustive]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpaqueIndexReplacements {
    indexes: std::collections::BTreeSet<(String, String)>,
}

impl OpaqueIndexReplacements {
    /// Create an empty allowlist (every opaque catalog index conflict fails closed).
    pub const fn new() -> Self {
        Self {
            indexes: std::collections::BTreeSet::new(),
        }
    }

    /// Allow planning `DropIndex` + `CreateIndex` to replace one reviewed
    /// opaque catalog index (for example a legacy partial index) on
    /// `table_name` that shares a declared ORM index's name and differs from
    /// the declaration.
    ///
    /// Replacement steps remain [`MigrationRisk::Destructive`] and still
    /// require [`ApplyOptions::allow_destructive`] at apply time. Any opaque
    /// index conflict not present in this allowlist continues to fail closed.
    pub fn allow(mut self, table_name: impl Into<String>, index_name: impl Into<String>) -> Self {
        self.indexes.insert((table_name.into(), index_name.into()));
        self
    }

    /// Allow planning `DropIndex` + `CreateIndex` to replace each reviewed
    /// `(table_name, index_name)` opaque catalog index in `indexes`.
    ///
    /// Replacement steps remain [`MigrationRisk::Destructive`] and still
    /// require [`ApplyOptions::allow_destructive`] at apply time. Any opaque
    /// index conflict not present in this allowlist continues to fail closed.
    pub fn allow_all<T, I>(mut self, indexes: impl IntoIterator<Item = (T, I)>) -> Self
    where
        T: Into<String>,
        I: Into<String>,
    {
        self.indexes.extend(
            indexes
                .into_iter()
                .map(|(table, index)| (table.into(), index.into())),
        );
        self
    }

    /// Returns `true` when no opaque catalog indexes are allowlisted for replacement.
    pub fn is_empty(&self) -> bool {
        self.indexes.is_empty()
    }

    /// Reviewed `(table_name, index_name)` opaque catalog indexes explicitly
    /// allowlisted for `DropIndex` + `CreateIndex` replacement.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.indexes
            .iter()
            .map(|(table, index)| (table.as_str(), index.as_str()))
    }

    pub(in super::super) fn allows(
        &self,
        backend: DatabaseBackend,
        table_name: &str,
        index_name: &str,
    ) -> bool {
        if self.indexes.is_empty() {
            return false;
        }
        let matches_table = |allowed: &str| match backend {
            DatabaseBackend::Sqlite => backend
                .identifier_part_name(allowed)
                .eq_ignore_ascii_case(&backend.identifier_part_name(table_name)),
            DatabaseBackend::Postgres => {
                super::super::dialect::postgres_resolved_identifier_parts(allowed)
                    == super::super::dialect::postgres_resolved_identifier_parts(table_name)
            }
            DatabaseBackend::Mssql => {
                match (
                    backend.mssql_schema_and_table(allowed),
                    backend.mssql_schema_and_table(table_name),
                ) {
                    (Some(a), Some(b)) => a == b,
                    _ => allowed == table_name,
                }
            }
            DatabaseBackend::Mysql => allowed == table_name,
        };
        let matches_index = |allowed: &str| match backend {
            DatabaseBackend::Sqlite => backend
                .identifier_part_name(allowed)
                .eq_ignore_ascii_case(&backend.identifier_part_name(index_name)),
            DatabaseBackend::Postgres => {
                super::super::dialect::postgres_resolved_identifier(allowed)
                    == super::super::dialect::postgres_resolved_identifier(index_name)
            }
            DatabaseBackend::Mssql => {
                backend.identifier_part_name(allowed) == backend.identifier_part_name(index_name)
            }
            DatabaseBackend::Mysql => allowed == index_name,
        };
        self.indexes.iter().any(|(allowed_table, allowed_index)| {
            matches_table(allowed_table) && matches_index(allowed_index)
        })
    }
}

/// Crate-private planning context pairing [`PlanOptions`] with an optional
/// [`OpaqueIndexReplacements`] allowlist.
#[derive(Clone, Copy, Debug)]
pub(in super::super) struct PlanSettings<'a> {
    pub(in super::super) options: PlanOptions,
    pub(in super::super) opaque_index_replacements: &'a OpaqueIndexReplacements,
}

impl<'a> PlanSettings<'a> {
    pub(in super::super) const fn new(
        options: PlanOptions,
        opaque_index_replacements: &'a OpaqueIndexReplacements,
    ) -> Self {
        Self {
            options,
            opaque_index_replacements,
        }
    }

    pub(in super::super) fn default_replacements() -> &'static OpaqueIndexReplacements {
        static EMPTY: OpaqueIndexReplacements = OpaqueIndexReplacements::new();
        &EMPTY
    }

    pub(in super::super) fn with_options(options: PlanOptions) -> Self {
        Self::new(options, Self::default_replacements())
    }

    pub(in super::super) fn default_settings() -> Self {
        Self::with_options(PlanOptions::default())
    }

    pub(in super::super) fn allows_replacing_opaque_index(
        &self,
        backend: DatabaseBackend,
        table_name: &str,
        index_name: &str,
    ) -> bool {
        self.opaque_index_replacements
            .allows(backend, table_name, index_name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaDiagnosticSeverity {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaDiagnosticKind {
    MissingTable,
    ExtraTable,
    MissingColumn,
    ExtraColumn,
    NullabilityMismatch,
    TypeMismatch,
    PrimaryKeyMismatch,
    IndexMismatch,
    UniqueConstraintMismatch,
    ForeignKeyMismatch,
    UnsupportedBackendCapability,
    WriteFieldOnReadOnlyBackend,
    ReadOnlyFieldWritable,
    RlsMismatch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaDiagnostic {
    pub severity: SchemaDiagnosticSeverity,
    pub kind: SchemaDiagnosticKind,
    pub table: Option<String>,
    pub column: Option<String>,
    pub message: String,
}

/// Structured result of validating a current schema model against a target model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaValidationReport {
    pub backend: &'static str,
    pub policy: SchemaPolicy,
    pub current_schema_hash: Option<String>,
    pub target_schema_hash: String,
    pub diagnostics: Vec<SchemaDiagnostic>,
}

impl SchemaValidationReport {
    pub fn has_errors(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == SchemaDiagnosticSeverity::Error)
    }
}

/// Risk of one migration step, ordered from least to most risky.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MigrationRisk {
    Additive,
    Compatible,
    Risky,
    Destructive,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlannedMigrationStep {
    pub step: MigrationStep,
    pub risk: MigrationRisk,
    pub reason: String,
}

/// A backend-rendered migration plan with stable hashes and risk-classified steps.
#[derive(Clone, Debug, PartialEq)]
pub struct PlannedMigration {
    pub version: String,
    pub description: String,
    pub backend: &'static str,
    pub source_schema_hash: Option<String>,
    pub target_schema_hash: String,
    pub plan_hash: String,
    pub steps: Vec<PlannedMigrationStep>,
    pub statements: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlannedSchemaUpgrade {
    pub stages: Vec<PlannedMigration>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppliedMigrationReport {
    pub version: String,
    pub dry_run: bool,
    pub statements_applied: usize,
    /// True when the version was already present in migration history and no
    /// statements were re-executed. Restart/idempotent apply paths set this.
    pub already_applied: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppliedSchemaUpgrade {
    pub applied: Vec<AppliedMigrationReport>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppliedMigrationRecord {
    pub version: String,
    pub description: String,
    pub applied_at: Option<String>,
    pub backend: Option<String>,
    pub graphql_orm_version: Option<String>,
    pub source_schema_hash: Option<String>,
    pub target_schema_hash: Option<String>,
    pub plan_hash: Option<String>,
    pub policy: Option<String>,
}

impl AppliedMigrationRecord {
    pub fn legacy(version: String) -> Self {
        Self {
            version,
            description: String::new(),
            applied_at: None,
            backend: None,
            graphql_orm_version: None,
            source_schema_hash: None,
            target_schema_hash: None,
            plan_hash: None,
            policy: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrationApplicationMetadata {
    pub backend: &'static str,
    pub graphql_orm_version: &'static str,
    pub source_schema_hash: Option<String>,
    pub target_schema_hash: String,
    pub plan_hash: String,
    pub policy: SchemaPolicy,
}
