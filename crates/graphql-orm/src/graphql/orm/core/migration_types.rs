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
/// One schema change in a migration plan.
///
/// A step describes the change structurally; [`MigrationPlan::statements`] holds the
/// backend SQL rendered for the steps. Every step is classified by
/// [`MigrationRisk`] when it is planned.
pub enum MigrationStep {
    /// Enable a database extension the target schema needs (PostgreSQL).
    EnableExtension {
        /// Extension name.
        name: String,
    },
    /// Create a table, with its columns, keys, indexes and constraints.
    CreateTable(TableModel),
    /// Drop a table and all of its data. Classified [`MigrationRisk::Destructive`].
    DropTable {
        /// Table to drop.
        table_name: String,
    },
    /// Add a column to an existing table.
    AddColumn {
        /// Table that receives the column.
        table_name: String,
        /// The column to add.
        column: ColumnModel,
    },
    /// Drop a column and its data. Classified [`MigrationRisk::Destructive`].
    DropColumn {
        /// Table that owns the column.
        table_name: String,
        /// Column to drop.
        column_name: String,
    },
    /// Change an existing column's type, nullability, default or key flags.
    AlterColumn {
        /// Table that owns the column.
        table_name: String,
        /// The column as it currently exists.
        before: ColumnModel,
        /// The column as the target schema declares it.
        after: ColumnModel,
    },
    /// Create a declared index.
    CreateIndex {
        /// Table the index belongs to.
        table_name: String,
        /// The index to create.
        index: IndexMetadata,
    },
    /// Drop an index. Classified [`MigrationRisk::Destructive`].
    DropIndex {
        /// Table the index belongs to.
        table_name: String,
        /// Name of the index to drop.
        index_name: String,
    },
    /// Create the backend's search structures for an entity's search index.
    CreateSearchIndex {
        /// Table of the searched entity.
        table_name: String,
        /// The search index to create.
        index: SearchIndexModel,
    },
    /// Drop an entity's search index structures.
    DropSearchIndex {
        /// Table of the searched entity.
        table_name: String,
        /// Name of the search index to drop.
        index_name: String,
    },
    /// Rebuild a search index whose declaration changed.
    AlterSearchIndex {
        /// Table of the searched entity.
        table_name: String,
        /// The search index as it currently exists.
        before: SearchIndexModel,
        /// The search index as the target schema declares it.
        after: SearchIndexModel,
    },
    /// Add a foreign-key constraint.
    AddForeignKey {
        /// Table that holds the referencing column.
        table_name: String,
        /// The foreign key to add.
        foreign_key: ForeignKeyModel,
    },
    /// Drop a foreign-key constraint. Classified [`MigrationRisk::Destructive`].
    DropForeignKey {
        /// Table that holds the referencing column.
        table_name: String,
        /// The foreign key to drop.
        foreign_key: ForeignKeyModel,
    },
    /// Change a table's append-only enforcement.
    SetAppendOnly {
        /// Managed physical table whose enforcement contract changes.
        table_name: String,
        /// Whether append-only enforcement is enabled after this step.
        enabled: bool,
        /// Whether enforcement admits exact ORM bounded-retention context.
        retention_purge: bool,
    },
    /// Replace a table's set of composite unique constraints.
    SetCompositeUniques {
        /// Table whose composite uniques change.
        table_name: String,
        /// Ordered column lists of the composite uniques that exist now.
        before: Vec<Vec<String>>,
        /// Ordered column lists of the composite uniques the target declares.
        after: Vec<Vec<String>>,
    },
    /// Replace a table's set of check constraints.
    SetCheckConstraints {
        /// Table whose check constraints change.
        table_name: String,
        /// The check constraints that exist now.
        before: Vec<CheckConstraintModel>,
        /// The check constraints the target declares.
        after: Vec<CheckConstraintModel>,
    },
}

#[derive(Clone, Debug, PartialEq)]
/// The ordered steps that turn one schema model into another, before any SQL is rendered.
pub struct SchemaDiff {
    /// The steps in the order they must run.
    pub steps: Vec<MigrationStep>,
}

#[derive(Clone, Debug, PartialEq)]
/// A rendered migration for one backend: its steps and the SQL for them.
pub struct MigrationPlan {
    /// Backend the statements were rendered for.
    pub backend: DatabaseBackend,
    /// The structural steps.
    pub steps: Vec<MigrationStep>,
    /// SQL statements in execution order. Not every step maps to exactly one statement.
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
    /// Whether generated create, update and delete operations may run.
    ///
    /// `true` for every policy except [`SchemaPolicy::ExternalReadOnly`]. In particular
    /// [`SchemaPolicy::ValidateOnly`] and [`SchemaPolicy::PlanOnly`] still allow entity
    /// writes: they restrict schema management, not data access.
    pub const fn allows_entity_writes(self) -> bool {
        !matches!(self, Self::ExternalReadOnly)
    }

    /// Whether the live schema may be validated against the entity metadata.
    ///
    /// Always `true`.
    pub const fn allows_validation(self) -> bool {
        true
    }

    /// Whether migration plans may be built.
    ///
    /// `true` for [`SchemaPolicy::ExternalWritable`], [`SchemaPolicy::PlanOnly`] and
    /// [`SchemaPolicy::Managed`]. Planning only reads the live schema; it never changes it.
    pub const fn allows_planning(self) -> bool {
        matches!(
            self,
            Self::ExternalWritable | Self::PlanOnly | Self::Managed
        )
    }

    /// Whether migrations may be applied to the database.
    ///
    /// `true` only for [`SchemaPolicy::Managed`]. This is the policy-level gate; applying
    /// additionally depends on the [`ApplyOptions`] safety switches.
    pub const fn allows_application(self) -> bool {
        matches!(self, Self::Managed)
    }

    /// The stable `snake_case` name of the policy, such as `"external_read_only"`.
    ///
    /// This is the form accepted by [`std::str::FromStr`] and recorded in migration history.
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

/// What planning knows about the live `__graphql_orm_retention_context`
/// table, which every purge-enabled SQLite table shares and which introspected
/// schemas do not list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in super::super) enum SqliteRetentionContext {
    /// No table was seen. Planning without a database always starts here; a
    /// purge-enabled table in the source schema still proves the context exists.
    #[default]
    Absent,
    /// The table has the ORM's exact shape and holds no committed marker.
    Usable,
    /// Something else has the name, or the table was changed.
    Damaged,
}

/// Crate-private planning context: [`PlanOptions`], an optional
/// [`OpaqueIndexReplacements`] allowlist and what a live read found.
#[derive(Clone, Copy, Debug)]
pub(in super::super) struct PlanSettings<'a> {
    pub(in super::super) options: PlanOptions,
    pub(in super::super) opaque_index_replacements: &'a OpaqueIndexReplacements,
    pub(in super::super) sqlite_retention_context: SqliteRetentionContext,
}

impl<'a> PlanSettings<'a> {
    pub(in super::super) const fn new(
        options: PlanOptions,
        opaque_index_replacements: &'a OpaqueIndexReplacements,
    ) -> Self {
        Self {
            options,
            opaque_index_replacements,
            sqlite_retention_context: SqliteRetentionContext::Absent,
        }
    }

    pub(in super::super) const fn with_sqlite_retention_context(
        mut self,
        context: SqliteRetentionContext,
    ) -> Self {
        self.sqlite_retention_context = context;
        self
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
/// How serious a [`SchemaDiagnostic`] is.
///
/// Only [`SchemaDiagnosticSeverity::Error`] makes [`SchemaValidationReport::has_errors`] true.
pub enum SchemaDiagnosticSeverity {
    /// Informational; never counted as an error.
    Info,
    /// A difference that does not by itself block use of the schema.
    Warning,
    /// The live schema does not match what the entity metadata requires.
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
/// The category of a [`SchemaDiagnostic`].
///
/// `UniqueConstraintMismatch`, `ForeignKeyMismatch` and `ReadOnlyFieldWritable` are part
/// of the vocabulary but the schema validator in this crate does not currently emit them.
pub enum SchemaDiagnosticKind {
    /// A table the entity metadata declares does not exist.
    MissingTable,
    /// A live table that the metadata does not declare.
    ExtraTable,
    /// A declared column is missing from the live table.
    MissingColumn,
    /// A live column that the metadata does not declare.
    ExtraColumn,
    /// A column's nullability differs from the declaration.
    NullabilityMismatch,
    /// A column's SQL type differs from the declaration.
    TypeMismatch,
    /// The primary-key columns differ from the declaration.
    PrimaryKeyMismatch,
    /// A declared index is missing or differs from the live index.
    IndexMismatch,
    /// A unique constraint differs from the declaration. Not currently emitted.
    UniqueConstraintMismatch,
    /// A foreign key differs from the declaration. Not currently emitted.
    ForeignKeyMismatch,
    /// The database lacks a capability the schema needs, such as a required PostgreSQL extension.
    UnsupportedBackendCapability,
    /// Informational note that a writable field is declared on a backend or policy that is read-only.
    WriteFieldOnReadOnlyBackend,
    /// A read-only field is writable. Not currently emitted.
    ReadOnlyFieldWritable,
    /// Row-level-security configuration differs from the declared policy (PostgreSQL).
    RlsMismatch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
/// One finding from validating a live schema against entity metadata.
pub struct SchemaDiagnostic {
    /// How serious the finding is.
    pub severity: SchemaDiagnosticSeverity,
    /// The category of the finding.
    pub kind: SchemaDiagnosticKind,
    /// The table concerned, when the finding is about one.
    pub table: Option<String>,
    /// The column concerned, when the finding is about one.
    pub column: Option<String>,
    /// Human-readable description. Intended for operators and logs.
    pub message: String,
}

/// Structured result of validating a current schema model against a target model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaValidationReport {
    /// Name of the backend that was validated.
    pub backend: &'static str,
    /// The schema policy in force during validation.
    pub policy: SchemaPolicy,
    /// Stable hash of the introspected live schema, when it was computed.
    pub current_schema_hash: Option<String>,
    /// Stable hash of the schema the entity metadata declares.
    pub target_schema_hash: String,
    /// All findings, including warnings and informational ones.
    pub diagnostics: Vec<SchemaDiagnostic>,
}

impl SchemaValidationReport {
    /// Whether any diagnostic has [`SchemaDiagnosticSeverity::Error`]. Warnings and info do not count.
    pub fn has_errors(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == SchemaDiagnosticSeverity::Error)
    }
}

/// Risk of one migration step, ordered from least to most risky.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MigrationRisk {
    /// Creates or extends structure without changing existing data or the behaviour of
    /// existing writes: new tables, nullable or defaulted columns, new indexes, stricter
    /// append-only enforcement.
    Additive,
    /// Changes column metadata without changing its SQL type.
    Compatible,
    /// Can fail or change behaviour on existing data: a required column without a default,
    /// tightening nullability, widening a column type, adding a foreign key, composite
    /// unique or check constraint, or dropping or altering a search index.
    Risky,
    /// Can lose data or constraints: dropping a table, column, index or foreign key,
    /// removing uniqueness or a primary key, a lossy type change, relaxing append-only
    /// enforcement, or removing or altering composite unique and check constraints. Applying
    /// such a step needs [`ApplyOptions::allow_destructive`].
    Destructive,
}

#[derive(Clone, Debug, PartialEq)]
/// A [`MigrationStep`] with its risk classification and the reason for it.
pub struct PlannedMigrationStep {
    /// The change.
    pub step: MigrationStep,
    /// How risky the change is.
    pub risk: MigrationRisk,
    /// Why the step has this risk. Intended for review output.
    pub reason: String,
}

/// A backend-rendered migration plan with stable hashes and risk-classified steps.
#[derive(Clone, Debug, PartialEq)]
pub struct PlannedMigration {
    /// Version identifier recorded in migration history once applied.
    pub version: String,
    /// Human-readable description recorded in migration history.
    pub description: String,
    /// Backend name the statements were rendered for.
    pub backend: &'static str,
    /// Stable hash of the live schema the plan was built against, when known.
    pub source_schema_hash: Option<String>,
    /// Stable hash of the schema the plan produces.
    pub target_schema_hash: String,
    /// Stable 64-bit hash (16 hex digits, FNV-1a, not cryptographic) of the backend, the
    /// risk-classified steps and the statements. It identifies a reviewed plan; it is not
    /// a tamper-proof signature.
    pub plan_hash: String,
    /// Steps with their risk classification.
    pub steps: Vec<PlannedMigrationStep>,
    /// SQL statements in execution order.
    pub statements: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
/// A multi-stage upgrade: each stage is a [`PlannedMigration`] applied in order.
pub struct PlannedSchemaUpgrade {
    /// The stages in the order they must be applied.
    pub stages: Vec<PlannedMigration>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
/// The outcome of applying one [`PlannedMigration`].
pub struct AppliedMigrationReport {
    /// Version of the migration.
    pub version: String,
    /// Whether [`ApplyOptions::dry_run`] was set; if so no SQL was executed.
    pub dry_run: bool,
    /// Number of statements executed. `0` for a dry run and for an already-applied
    /// version; otherwise the plan's statement count.
    pub statements_applied: usize,
    /// True when the version was already present in migration history and no
    /// statements were re-executed. Restart/idempotent apply paths set this.
    pub already_applied: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
/// The outcome of applying a [`PlannedSchemaUpgrade`].
pub struct AppliedSchemaUpgrade {
    /// One report per stage, in application order.
    pub applied: Vec<AppliedMigrationReport>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
/// A row of migration history read back from `__graphql_orm_migrations`.
///
/// Metadata columns are `None` for rows written before they were recorded.
pub struct AppliedMigrationRecord {
    /// Migration version.
    pub version: String,
    /// Description recorded at apply time.
    pub description: String,
    /// Database timestamp of the application, as text in the backend's own format.
    pub applied_at: Option<String>,
    /// Backend the migration was applied on.
    pub backend: Option<String>,
    /// Version of this crate that applied the migration.
    pub graphql_orm_version: Option<String>,
    /// Stable hash of the schema before the migration.
    pub source_schema_hash: Option<String>,
    /// Stable hash of the schema after the migration.
    pub target_schema_hash: Option<String>,
    /// Hash of the applied plan; see [`PlannedMigration::plan_hash`].
    pub plan_hash: Option<String>,
    /// [`SchemaPolicy::as_str`] name of the policy in force when applied.
    pub policy: Option<String>,
}

impl AppliedMigrationRecord {
    /// A record for a history row that carries only a version: empty description and no metadata.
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
/// Provenance written to migration history alongside a successfully applied migration.
pub struct MigrationApplicationMetadata {
    /// Backend name.
    pub backend: &'static str,
    /// Version of this crate applying the migration.
    pub graphql_orm_version: &'static str,
    /// Stable hash of the schema before the migration, when known.
    pub source_schema_hash: Option<String>,
    /// Stable hash of the schema after the migration.
    pub target_schema_hash: String,
    /// Hash of the applied plan.
    pub plan_hash: String,
    /// Schema policy in force when applied.
    pub policy: SchemaPolicy,
}
