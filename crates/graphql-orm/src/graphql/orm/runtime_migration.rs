//! Bounded runtime conversion and owned canonical migration plans.
//!
//! Planning reads catalog state only. The host supplies persistent table ownership;
//! applying is a separate managed-policy operation and never reconciles host RLS.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use super::core::*;
use super::dialect::{DatabaseBackend, SqlDialect};
use super::migrations::{
    DefaultEquivalence, build_migration_plan_views_with, classify_migration_step_context,
    migration_step_table_name,
};
use super::owned_schema::{
    IndexModel, OwnedMigrationStep, OwnedSchemaModel, OwnedTableModel, StepRef,
    add_owned_generated_index,
};
use super::runtime_schema::*;
use super::schema_manager::{
    SchemaManager, reject_migration_risks, stable_plan_hash_views, validate_schema_views,
};
use super::{NoDefaultBackend, OrmBackend};
use super::{RuntimeTypedDefault, RuntimeValue};

/// Stable classification of a runtime physical conversion/planning failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeMigrationDiagnosticCode {
    /// This backend has not opted into runtime migration execution.
    UnsupportedBackend,
    /// No supported generator is defined for the field.
    UnsupportedGeneration,
    /// Default semantics cannot be represented faithfully.
    UnsupportedDefault,
    /// Live foreign-key semantics cannot be represented without changing behavior.
    UnsupportedForeignKey,
    /// Invalid or unsupported canonical physical definition.
    InvalidPhysicalContract,
    /// Physical or diagnostic names collide across composed targets.
    TargetCollision,
    /// The target requests tables outside explicit host ownership.
    OwnershipMismatch,
    /// A change would affect an external dependent object/table.
    UnmanagedDependency,
    /// A configured resource bound was exceeded.
    LimitExceeded,
    /// Schema policy refuses the requested operation.
    PolicyDenied,
    /// The reviewed live baseline or plan integrity no longer matches.
    BaselineMismatch,
    /// A search declaration names a PostgreSQL text search configuration that
    /// does not exist in `pg_ts_config`.
    UnknownSearchLanguage,
    /// A search backfill was requested for a collection without search, or
    /// whose search storage does not exist.
    SearchNotDeclared,
    /// A search backfill was given a schema whose search declaration for the
    /// collection differs from the stored index configuration, for example a
    /// stale schema after the index was recreated. Nothing was written. One
    /// diagnostic per differing part, whose `subject` is `fields` (entries,
    /// weights, JSON paths and their columns), `language`, `tokenizer`
    /// (including `remove_diacritics`), `min_token_len` or `index` (table,
    /// type, key or storage strategy).
    SearchConfigurationMismatch,
}

/// A structured diagnostic identifies schema members without including default values or SQL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeMigrationDiagnostic {
    /// Stable machine-readable classification.
    pub code: RuntimeMigrationDiagnosticCode,
    /// Stable collection ID, when conversion identified a collection.
    pub collection: Option<CollectionId>,
    /// Stable field/index/relation ID, when known.
    pub subject: Option<String>,
}

/// Complete structured conversion diagnostics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeMigrationDiagnostics(pub Vec<RuntimeMigrationDiagnostic>);
impl fmt::Display for RuntimeMigrationDiagnostics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "runtime migration rejected ({} diagnostics)",
            self.0.len()
        )
    }
}
impl std::error::Error for RuntimeMigrationDiagnostics {}

/// Runtime migration failure. Database sources remain available to the trusted host.
#[derive(Debug)]
pub enum RuntimeMigrationError {
    /// Structured capability, scope, bounds or integrity rejection.
    Diagnostics(RuntimeMigrationDiagnostics),
    /// Backend execution failure.
    Database(sqlx::Error),
}
impl fmt::Display for RuntimeMigrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Diagnostics(d) => d.fmt(f),
            Self::Database(_) => f.write_str("runtime migration database failure"),
        }
    }
}
impl std::error::Error for RuntimeMigrationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Diagnostics(d) => Some(d),
            Self::Database(e) => Some(e),
        }
    }
}
impl From<sqlx::Error> for RuntimeMigrationError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}
impl From<RuntimeMigrationDiagnostics> for RuntimeMigrationError {
    fn from(diagnostics: RuntimeMigrationDiagnostics) -> Self {
        Self::Diagnostics(diagnostics)
    }
}
/// `TargetCollision` naming the base table and the contested helper table.
fn search_helper_conflict(conflict: super::SearchHelperTableConflict) -> RuntimeMigrationError {
    RuntimeMigrationError::Diagnostics(RuntimeMigrationDiagnostics(vec![
        RuntimeMigrationDiagnostic {
            code: RuntimeMigrationDiagnosticCode::TargetCollision,
            collection: CollectionId::new(conflict.table).ok(),
            subject: Some(conflict.helper_table),
        },
    ]))
}

pub(super) fn rejection(code: RuntimeMigrationDiagnosticCode) -> RuntimeMigrationDiagnostics {
    RuntimeMigrationDiagnostics(vec![RuntimeMigrationDiagnostic {
        code,
        collection: None,
        subject: None,
    }])
}

/// Bounds applied before conversion allocations and to the completed canonical target/plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeMigrationLimits {
    /// Maximum collections/tables.
    pub max_collections: usize,
    /// Maximum fields in one collection/table.
    pub max_fields: usize,
    /// Maximum indexes on one collection/table.
    pub max_indexes: usize,
    /// Maximum relations/FKs on one collection/table.
    pub max_relations: usize,
    /// Maximum ordered key/index arity.
    pub max_key_members: usize,
    /// Maximum literal/default expression bytes per field.
    pub max_default_bytes: usize,
    /// Maximum aggregate serialized definition bytes.
    pub max_target_bytes: usize,
    /// Maximum migration steps.
    pub max_plan_steps: usize,
    /// Maximum rendered statements.
    pub max_plan_statements: usize,
    /// Maximum aggregate rendered statement bytes.
    pub max_plan_bytes: usize,
}
impl Default for RuntimeMigrationLimits {
    fn default() -> Self {
        Self {
            max_collections: 512,
            max_fields: 256,
            max_indexes: 128,
            max_relations: 128,
            max_key_members: 32,
            max_default_bytes: 65536,
            max_target_bytes: 8 * 1024 * 1024,
            max_plan_steps: 16384,
            max_plan_statements: 32768,
            max_plan_bytes: 8 * 1024 * 1024,
        }
    }
}

/// Explicit trusted managed-table ownership, independent of the current target.
///
/// Retain intentionally removed tables in this set to review guarded drops.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedTableSet(BTreeSet<String>);
impl ManagedTableSet {
    /// Validate portable trusted table identifiers, rejecting ORM-reserved infrastructure.
    ///
    /// The set is host-trusted ownership, not a runtime definition, so it
    /// accepts names that runtime schema validation reserves (such as
    /// `graphql_orm_` or `pg_` tables), except `__graphql_orm_` infrastructure.
    pub fn new(
        tables: impl IntoIterator<Item = String>,
    ) -> Result<Self, RuntimeMigrationDiagnostics> {
        let mut set = BTreeSet::new();
        for table in tables {
            if !portable_identifier(&table)
                || table.starts_with("__graphql_orm_")
                || !set.insert(table)
            {
                return Err(rejection(RuntimeMigrationDiagnosticCode::OwnershipMismatch));
            }
            if set.len() > RuntimeMigrationLimits::default().max_collections {
                return Err(rejection(RuntimeMigrationDiagnosticCode::LimitExceeded));
            }
        }
        Ok(Self(set))
    }
    /// Owned physical identifiers in deterministic order.
    pub fn tables(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }
    /// Whether the trusted set owns this exact physical table.
    pub fn contains(&self, table: &str) -> bool {
        self.0.contains(table)
    }
}
fn portable_identifier(value: &str) -> bool {
    let mut chars = value.chars();
    !value.is_empty()
        && value.len() <= MAX_PHYSICAL_IDENTIFIER_LEN
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

impl ValidatedRuntimeSchema {
    /// Convert the existing runtime IR into the canonical physical target without I/O or leaks.
    pub fn physical_schema<B: RuntimeMigrationBackend>(
        &self,
        limits: RuntimeMigrationLimits,
    ) -> Result<OwnedSchemaModel, RuntimeMigrationDiagnostics> {
        if !B::RUNTIME_MIGRATIONS_SUPPORTED {
            return Err(rejection(
                RuntimeMigrationDiagnosticCode::UnsupportedBackend,
            ));
        }
        let mut diagnostics = Vec::new();
        let schema = self.schema();
        if schema.collections.len() > limits.max_collections {
            return Err(rejection(RuntimeMigrationDiagnosticCode::LimitExceeded));
        }
        let mut definition_bytes = BoundedDefinitionWriter::new(limits.max_target_bytes);
        for collection in &schema.collections {
            let mut scoped = |code, subject: Option<String>| {
                diagnostics.push(RuntimeMigrationDiagnostic {
                    code,
                    collection: Some(collection.id.clone()),
                    subject,
                })
            };
            if collection.fields.len() > limits.max_fields
                || collection.indexes.len() > limits.max_indexes
                || collection.relations.len() > limits.max_relations
                || collection.primary_key.len() > limits.max_key_members
                || collection
                    .composite_unique
                    .iter()
                    .any(|key| key.len() > limits.max_key_members)
                || collection
                    .indexes
                    .iter()
                    .any(|index| index.fields.len() > limits.max_key_members)
                || collection
                    .relations
                    .iter()
                    .any(|relation| relation.key_pairs.len() > limits.max_key_members)
            {
                scoped(RuntimeMigrationDiagnosticCode::LimitExceeded, None);
            }
            if collection.physical_table.starts_with("__graphql_orm_") {
                scoped(
                    RuntimeMigrationDiagnosticCode::InvalidPhysicalContract,
                    None,
                );
            }
            // Count without allocating a serialized catalog copy.
            serde_json::to_writer(&mut definition_bytes, collection)
                .map_err(|_| rejection(RuntimeMigrationDiagnosticCode::LimitExceeded))?;
            for field in &collection.fields {
                if field.generated
                    && field.default.is_none()
                    && field.value_kind != RuntimeValueKind::Uuid
                {
                    scoped(
                        RuntimeMigrationDiagnosticCode::UnsupportedGeneration,
                        Some(field.id.as_str().into()),
                    );
                }
                if matches!(&field.default, Some(RuntimeDefault::Literal(value)) if value.len() > limits.max_default_bytes)
                {
                    scoped(
                        RuntimeMigrationDiagnosticCode::LimitExceeded,
                        Some(field.id.as_str().into()),
                    );
                }
            }
        }
        if definition_bytes.size > limits.max_target_bytes {
            diagnostics.push(RuntimeMigrationDiagnostic {
                code: RuntimeMigrationDiagnosticCode::LimitExceeded,
                collection: None,
                subject: None,
            });
        }
        if !diagnostics.is_empty() {
            return Err(RuntimeMigrationDiagnostics(diagnostics));
        }
        let by_id = schema
            .collections
            .iter()
            .map(|c| (&c.id, c))
            .collect::<BTreeMap<_, _>>();
        let mut tables = Vec::with_capacity(schema.collections.len());
        for collection in &schema.collections {
            let fields = collection
                .fields
                .iter()
                .map(|f| (&f.id, f))
                .collect::<BTreeMap<_, _>>();
            let column_name = |id: &FieldId| fields[id].physical_column.clone();
            let keys = collection
                .primary_key
                .iter()
                .map(column_name)
                .collect::<Vec<_>>();
            let mut table = OwnedTableModel {
                entity_name: collection.api_type_name.clone(),
                table_name: collection.physical_table.clone(),
                primary_key: keys[0].clone(),
                primary_keys: keys,
                default_sort: collection
                    .default_order
                    .iter()
                    .map(|term| {
                        format!(
                            "{} {}",
                            fields[&term.field].physical_column,
                            match term.direction {
                                RuntimeOrderDirection::Asc => "ASC",
                                RuntimeOrderDirection::Desc => "DESC",
                            }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", "),
                columns: collection
                    .fields
                    .iter()
                    .map(|field| {
                        Ok(ColumnModel {
                            name: field.physical_column.clone(),
                            sql_type: runtime_sql_type(B::DIALECT, field.value_kind),
                            spatial: None,
                            nullable: field.nullable,
                            is_primary_key: collection.primary_key.contains(&field.id),
                            is_unique: field.unique,
                            default: runtime_default(B::DIALECT, field)?.map(|v| {
                                super::dialect::canonicalize_column_default_expression(&v)
                            }),
                        })
                    })
                    .collect::<Result<Vec<_>, RuntimeMigrationDiagnostics>>()?,
                indexes: collection
                    .indexes
                    .iter()
                    .map(|index| {
                        let mut owned = IndexModel::new(
                            index.name.clone(),
                            index.fields.iter().map(column_name).collect(),
                        );
                        owned.is_unique = index.unique;
                        owned
                    })
                    .collect(),
                composite_unique_indexes: collection
                    .composite_unique
                    .iter()
                    .map(|key| key.iter().map(column_name).collect())
                    .collect(),
                foreign_keys: collection
                    .relations
                    .iter()
                    .filter(|r| r.enforce_foreign_key)
                    .map(|relation| {
                        let target = by_id[&relation.target];
                        ForeignKeyModel {
                            constraint_name: None,
                            column_pairs: relation
                                .key_pairs
                                .iter()
                                .map(|pair| ForeignKeyColumnPairModel {
                                    source_column: column_name(&pair.source),
                                    target_column: target
                                        .fields
                                        .iter()
                                        .find(|field| field.id == pair.target)
                                        .expect("validated relation target member")
                                        .physical_column
                                        .clone(),
                                })
                                .collect(),
                            target_table: target.physical_table.clone(),
                            is_multiple: relation.cardinality == RelationCardinality::Many,
                            on_delete: relation
                                .on_delete
                                .clone()
                                .expect("validated enforcing relation delete action"),
                        }
                    })
                    .collect(),
                search_indexes: collection
                    .search
                    .as_ref()
                    .map(|search| {
                        vec![runtime_search_index(
                            collection,
                            search,
                            &column_name,
                            B::DIALECT,
                        )]
                    })
                    .unwrap_or_default(),
                append_only: collection.append_only,
                retention_purge: collection.retention_purge,
                check_constraints: vec![],
            };
            for field in &collection.fields {
                if field.filterable {
                    add_owned_generated_index(&mut table, &[&field.physical_column]);
                }
            }
            for relation in collection
                .relations
                .iter()
                .filter(|r| r.enforce_foreign_key)
            {
                let columns = relation
                    .key_pairs
                    .iter()
                    .map(|pair| fields[&pair.source].physical_column.as_str())
                    .collect::<Vec<_>>();
                add_owned_generated_index(&mut table, &columns);
            }
            tables.push(table);
        }
        // The same generated-index rule serves forward and inverse relations,
        // including non-enforcing logical relations on target columns.
        for collection in &schema.collections {
            for relation in &collection.relations {
                let (table_name, columns) = if relation.cardinality == RelationCardinality::Many {
                    let target = by_id[&relation.target];
                    (
                        &target.physical_table,
                        relation
                            .key_pairs
                            .iter()
                            .map(|pair| {
                                target
                                    .fields
                                    .iter()
                                    .find(|field| field.id == pair.target)
                                    .expect("validated member")
                                    .physical_column
                                    .as_str()
                            })
                            .collect::<Vec<_>>(),
                    )
                } else {
                    (
                        &collection.physical_table,
                        relation
                            .key_pairs
                            .iter()
                            .map(|pair| {
                                collection
                                    .fields
                                    .iter()
                                    .find(|field| field.id == pair.source)
                                    .expect("validated member")
                                    .physical_column
                                    .as_str()
                            })
                            .collect::<Vec<_>>(),
                    )
                };
                let table = tables
                    .iter_mut()
                    .find(|table| &table.table_name == table_name)
                    .expect("validated target");
                add_owned_generated_index(table, &columns);
            }
        }
        // One ORM-owned link table per join table; inverse declarations share it.
        let mut join_tables = BTreeSet::new();
        for collection in &schema.collections {
            for relation in &collection.relations {
                let Some(join) = &relation.join else {
                    continue;
                };
                if !join_tables.insert(join.physical_table.to_ascii_lowercase()) {
                    continue;
                }
                let target = by_id[&relation.target];
                let side = |columns: &[RuntimeJoinColumn], owner: &RuntimeCollection| {
                    columns
                        .iter()
                        .map(|c| {
                            let field = owner
                                .fields
                                .iter()
                                .find(|f| f.id == c.field)
                                .expect("validated join key member");
                            (
                                c.column.clone(),
                                field.physical_column.clone(),
                                field.value_kind,
                            )
                        })
                        .collect::<Vec<_>>()
                };
                let source = side(&join.source, collection);
                let target_side = side(&join.target, target);
                let keys = source
                    .iter()
                    .chain(&target_side)
                    .map(|(column, _, _)| column.clone())
                    .collect::<Vec<_>>();
                let foreign_key = |side: &[(String, String, RuntimeValueKind)],
                                   owner: &RuntimeCollection| {
                    ForeignKeyModel {
                        constraint_name: None,
                        column_pairs: side
                            .iter()
                            .map(|(column, referenced, _)| ForeignKeyColumnPairModel {
                                source_column: column.clone(),
                                target_column: referenced.clone(),
                            })
                            .collect(),
                        target_table: owner.physical_table.clone(),
                        is_multiple: true,
                        on_delete: DeletePolicy::Cascade,
                    }
                };
                let mut table = OwnedTableModel {
                    entity_name: join.physical_table.clone(),
                    table_name: join.physical_table.clone(),
                    primary_key: keys[0].clone(),
                    primary_keys: keys.clone(),
                    default_sort: keys
                        .iter()
                        .map(|key| format!("{key} ASC"))
                        .collect::<Vec<_>>()
                        .join(", "),
                    columns: source
                        .iter()
                        .chain(&target_side)
                        .map(|(column, _, kind)| ColumnModel {
                            name: column.clone(),
                            sql_type: runtime_sql_type(B::DIALECT, *kind),
                            spatial: None,
                            nullable: false,
                            is_primary_key: true,
                            is_unique: false,
                            default: None,
                        })
                        .collect(),
                    indexes: vec![],
                    composite_unique_indexes: vec![],
                    foreign_keys: vec![
                        foreign_key(&source, collection),
                        foreign_key(&target_side, target),
                    ],
                    search_indexes: vec![],
                    append_only: false,
                    retention_purge: false,
                    check_constraints: vec![],
                };
                // The primary key serves source lookups; index the target side for
                // reverse reads and cascades (a composite key does not cover it).
                let target_columns = target_side
                    .iter()
                    .map(|(column, _, _)| column.as_str())
                    .collect::<Vec<_>>();
                table.indexes.push(IndexModel::new(
                    super::core::generated_index_name(&table.table_name, &target_columns),
                    target_columns.iter().map(|c| (*c).to_owned()).collect(),
                ));
                tables.push(table);
            }
        }
        let target = OwnedSchemaModel {
            extensions: vec![],
            tables,
            limits,
        };
        target
            .validate_physical_contract()
            .map_err(|_| rejection(RuntimeMigrationDiagnosticCode::InvalidPhysicalContract))?;
        target.check_limits(limits)?;
        Ok(target)
    }
}
/// The search storage model a runtime collection's declaration plans on
/// `backend`, or none without search. A backfill compares it with the stored
/// metadata so it never writes documents for a different declaration.
pub(crate) fn runtime_search_index_model(
    collection: &RuntimeCollection,
    backend: DatabaseBackend,
) -> Option<SearchIndexModel> {
    let search = collection.search.as_ref()?;
    let column_name = |id: &FieldId| {
        collection
            .fields
            .iter()
            .find(|field| &field.id == id)
            .map(|field| field.physical_column.clone())
            .unwrap_or_default()
    };
    Some(runtime_search_index(
        collection,
        search,
        &column_name,
        backend,
    ))
}

/// The search storage model of one runtime collection, named like a static
/// entity's so the existing renderers, introspection and drift detection apply.
fn runtime_search_index(
    collection: &RuntimeCollection,
    search: &RuntimeSearch,
    column_name: &dyn Fn(&FieldId) -> String,
    backend: DatabaseBackend,
) -> SearchIndexModel {
    let weight = |weight: RuntimeSearchWeight| match weight {
        RuntimeSearchWeight::A => SearchWeight::A,
        RuntimeSearchWeight::B => SearchWeight::B,
        RuntimeSearchWeight::C => SearchWeight::C,
        RuntimeSearchWeight::D => SearchWeight::D,
    };
    let field_name = |id: &FieldId| {
        collection
            .fields
            .iter()
            .find(|field| &field.id == id)
            .map(|field| field.api_name.clone())
            .unwrap_or_default()
    };
    let tokenizer = match (search.effective_tokenizer(), search.remove_diacritics) {
        (RuntimeSearchTokenizer::Unicode61, true) => "unicode61 remove_diacritics 2",
        (RuntimeSearchTokenizer::Unicode61, false) => "unicode61",
        (RuntimeSearchTokenizer::Porter, true) => "porter unicode61 remove_diacritics 2",
        (RuntimeSearchTokenizer::Porter, false) => "porter unicode61",
        (RuntimeSearchTokenizer::Ascii, _) => "ascii",
    };
    SearchIndexModel {
        name: bounded_search_identifier(format!(
            "idx_gom_search_{}_vector",
            collection.physical_table.replace('.', "_")
        )),
        table_name: collection.physical_table.clone(),
        entity_name: collection.api_type_name.clone(),
        primary_key: column_name(&collection.primary_key[0]),
        strategy: match backend {
            DatabaseBackend::Postgres => SearchIndexStrategy::PostgresTsvector,
            _ => SearchIndexStrategy::SqliteFts5,
        },
        language: search.effective_language().to_string(),
        tokenizer: tokenizer.to_string(),
        min_token_len: usize::from(search.effective_min_token_len()),
        // Runtime search is native only; it never degrades to fallback scoring.
        fallback_enabled: false,
        fields: search
            .fields
            .iter()
            .filter(|entry| entry.json_path.is_none())
            .map(|entry| SearchFieldModel {
                field_name: field_name(&entry.field),
                column_name: column_name(&entry.field),
                weight: weight(entry.weight),
                alias: None,
                policy: None,
            })
            .collect(),
        json_paths: search
            .fields
            .iter()
            .filter_map(|entry| {
                Some(SearchJsonPathModel {
                    field_name: field_name(&entry.field),
                    column_name: column_name(&entry.field),
                    path: entry.json_path.clone()?,
                    weight: weight(entry.weight),
                    policy: None,
                })
            })
            .collect(),
        relations: Vec::new(),
        readiness_tracked: true,
    }
}

/// The macros' generated-identifier bound: at most 63 bytes, with a stable
/// FNV-1a suffix when the full name is longer.
fn bounded_search_identifier(full: String) -> String {
    const MAX: usize = 63;
    if full.len() <= MAX {
        return full;
    }
    let mut hash = 0xcbf29ce484222325u64;
    for byte in full.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let mut prefix_len = MAX - 17;
    while !full.is_char_boundary(prefix_len) {
        prefix_len -= 1;
    }
    format!("{}_{hash:016x}", &full[..prefix_len])
}

fn runtime_sql_type(backend: DatabaseBackend, kind: RuntimeValueKind) -> String {
    // SQLite stores the scaled mantissa with INTEGER affinity (the name contains
    // `INT`). Carrying precision and scale in the declared type makes a
    // definition change a detectable column-type change instead of a silent
    // reinterpretation of stored mantissas.
    if let RuntimeValueKind::Decimal(definition) = kind {
        let (precision, scale) = (definition.precision(), definition.scale());
        return match backend {
            DatabaseBackend::Sqlite => format!("INTEGER_DECIMAL({precision},{scale})"),
            DatabaseBackend::Postgres => format!("NUMERIC({precision},{scale})"),
            _ => format!("DECIMAL({precision},{scale})"),
        };
    }
    match (backend, kind) {
        (DatabaseBackend::Postgres, RuntimeValueKind::Boolean) => "BOOLEAN",
        (_, RuntimeValueKind::Boolean | RuntimeValueKind::Integer)
            if backend == DatabaseBackend::Sqlite =>
        {
            "INTEGER"
        }
        (_, RuntimeValueKind::Integer) => "BIGINT",
        (DatabaseBackend::Postgres, RuntimeValueKind::Float) => "DOUBLE PRECISION",
        (_, RuntimeValueKind::Float) => "REAL",
        (DatabaseBackend::Postgres, RuntimeValueKind::Uuid) => "UUID",
        (DatabaseBackend::Postgres, RuntimeValueKind::Json) => "JSONB",
        (DatabaseBackend::Postgres, RuntimeValueKind::Bytes) => "BYTEA",
        (_, RuntimeValueKind::Bytes) => "BLOB",
        (DatabaseBackend::Postgres, RuntimeValueKind::DateTime) => "TIMESTAMPTZ",
        _ => "TEXT",
    }
    .to_owned()
}
/// The database-clock expression of `CurrentTimestamp` for a runtime `DateTime`
/// column: canonical runtime text on SQLite, `timestamptz` on PostgreSQL. Shared
/// by column defaults and automatic-timestamp writes so both encode identically.
pub(super) const fn runtime_datetime_now_sql(backend: DatabaseBackend) -> &'static str {
    match backend {
        DatabaseBackend::Sqlite => "strftime('%Y-%m-%dT%H:%M:%f000Z', 'now')",
        _ => "CURRENT_TIMESTAMP",
    }
}

fn runtime_default(
    backend: DatabaseBackend,
    field: &RuntimeField,
) -> Result<Option<String>, RuntimeMigrationDiagnostics> {
    // An automatic timestamp's physical default backfills existing rows when the
    // column is added and keeps inserts that bypass the runtime engine consistent.
    match field.effective_default() {
        None => Ok(None),
        Some(RuntimeDefault::CurrentTimestamp) => match field.value_kind {
            RuntimeValueKind::Integer => Ok(Some(backend.current_epoch_expr().into())),
            RuntimeValueKind::DateTime => Ok(Some(runtime_datetime_now_sql(backend).into())),
            _ => Err(rejection(
                RuntimeMigrationDiagnosticCode::UnsupportedDefault,
            )),
        },
        Some(default @ RuntimeDefault::Literal(value)) => {
            let unsupported = || rejection(RuntimeMigrationDiagnosticCode::UnsupportedDefault);
            let quoted = || backend.render_string_literal(value).ok_or_else(unsupported);
            Ok(Some(match (field.value_kind, backend) {
                (RuntimeValueKind::String | RuntimeValueKind::Uuid, _) => quoted()?,
                (
                    RuntimeValueKind::Boolean | RuntimeValueKind::Integer | RuntimeValueKind::Float,
                    _,
                ) => value.clone(),
                (RuntimeValueKind::Json, DatabaseBackend::Postgres) => {
                    format!("{}::jsonb", quoted()?)
                }
                (RuntimeValueKind::DateTime, DatabaseBackend::Postgres) => {
                    format!("{}::timestamptz", quoted()?)
                }
                (RuntimeValueKind::Json | RuntimeValueKind::DateTime, DatabaseBackend::Sqlite) => {
                    quoted()?
                }
                // The canonical literal on PostgreSQL; the scaled mantissa on SQLite.
                (
                    RuntimeValueKind::Decimal(_),
                    DatabaseBackend::Sqlite | DatabaseBackend::Postgres,
                ) => {
                    let Ok(RuntimeTypedDefault::Value(RuntimeValue::Decimal(decimal))) =
                        default.typed(field.value_kind)
                    else {
                        return Err(rejection(
                            RuntimeMigrationDiagnosticCode::UnsupportedDefault,
                        ));
                    };
                    if backend == DatabaseBackend::Sqlite {
                        decimal.scaled_i64().to_string()
                    } else {
                        value.clone()
                    }
                }
                (RuntimeValueKind::Bytes, DatabaseBackend::Sqlite | DatabaseBackend::Postgres) => {
                    let Ok(RuntimeTypedDefault::Value(RuntimeValue::Bytes(bytes))) =
                        default.typed(RuntimeValueKind::Bytes)
                    else {
                        return Err(rejection(
                            RuntimeMigrationDiagnosticCode::UnsupportedDefault,
                        ));
                    };
                    let hex = super::core::encode_hex_lower(&bytes);
                    if backend == DatabaseBackend::Sqlite {
                        format!("X'{}'", hex.to_ascii_uppercase())
                    } else {
                        format!(
                            "{}::bytea",
                            backend
                                .render_string_literal(&format!("\\x{hex}"))
                                .ok_or_else(unsupported)?
                        )
                    }
                }
                _ => {
                    return Err(rejection(
                        RuntimeMigrationDiagnosticCode::UnsupportedDefault,
                    ));
                }
            }))
        }
    }
}

impl OwnedSchemaModel {
    /// Compose host-owned static/system entities, preserving all physical policy metadata.
    /// RLS declarations remain on the separate existing [`SchemaTarget`] path.
    pub fn with_static_entities(
        mut self,
        entities: &[&EntityMetadata],
    ) -> Result<Self, RuntimeMigrationDiagnostics> {
        if let Some((entity, relation, _message)) =
            super::core::find_invalid_relation_metadata(entities)
        {
            return Err(RuntimeMigrationDiagnostics(vec![
                RuntimeMigrationDiagnostic {
                    code: RuntimeMigrationDiagnosticCode::InvalidPhysicalContract,
                    collection: CollectionId::new(entity.table_name).ok(),
                    subject: Some(relation.field_name.to_owned()),
                },
            ]));
        }
        let other = Self::from_entities(entities);
        self.tables.extend(other.tables);
        self.extensions.extend(other.extensions);
        self.extensions.sort();
        self.extensions.dedup();
        let mut names = BTreeSet::new();
        let mut labels = BTreeSet::new();
        if self.tables.iter().any(|table| {
            !names.insert(table.table_name.clone()) || !labels.insert(table.entity_name.clone())
        }) {
            return Err(rejection(RuntimeMigrationDiagnosticCode::TargetCollision));
        }
        let physical = self
            .tables
            .iter()
            .map(|t| (t.entity_name.clone(), t.table_name.clone()))
            .collect::<BTreeMap<_, _>>();
        for table in &mut self.tables {
            for foreign_key in &mut table.foreign_keys {
                if let Some(name) = physical.get(&foreign_key.target_table) {
                    foreign_key.target_table.clone_from(name);
                }
            }
        }
        self.check_limits(self.limits)?;
        self.validate_physical_contract()
            .map_err(|_| rejection(RuntimeMigrationDiagnosticCode::InvalidPhysicalContract))?;
        Ok(self)
    }
    fn check_limits(
        &self,
        limits: RuntimeMigrationLimits,
    ) -> Result<(), RuntimeMigrationDiagnostics> {
        self.check_limits_size(limits).map(|_| ())
    }
    fn check_limits_size(
        &self,
        limits: RuntimeMigrationLimits,
    ) -> Result<usize, RuntimeMigrationDiagnostics> {
        if self.tables.len() > limits.max_collections
            || self.tables.iter().any(|table| {
                table.columns.len() > limits.max_fields
                    || table.indexes.len() > limits.max_indexes
                    || table.foreign_keys.len() > limits.max_relations
                    || table.primary_keys().len() > limits.max_key_members
                    || table.columns.iter().any(|column| {
                        column
                            .default
                            .as_ref()
                            .is_some_and(|value| value.len() > limits.max_default_bytes)
                    })
                    || table.indexes.iter().any(|index| {
                        index.columns.len() > limits.max_key_members
                            || index.included_columns.len() > limits.max_fields
                    })
                    || table
                        .composite_unique_indexes
                        .iter()
                        .any(|key| key.len() > limits.max_key_members)
                    || table
                        .foreign_keys
                        .iter()
                        .any(|fk| fk.column_pairs.len() > limits.max_key_members)
            })
        {
            return Err(rejection(RuntimeMigrationDiagnosticCode::LimitExceeded));
        }
        // The canonical Debug view includes every stored string, including checks,
        // predicates, FK members and search metadata; writing counts, never copies.
        let mut writer = BoundedDefinitionWriter::new(limits.max_target_bytes);
        std::fmt::write(&mut writer, format_args!("{:?}", self.borrowed()))
            .map_err(|_| rejection(RuntimeMigrationDiagnosticCode::LimitExceeded))?;
        Ok(writer.size)
    }
}

/// Read-only inspection of one classified owned canonical step.
#[derive(Clone, Debug)]
pub struct OwnedPlannedMigrationStep {
    step: OwnedMigrationStep,
    risk: MigrationRisk,
    reason: String,
}
impl OwnedPlannedMigrationStep {
    /// Existing canonical risk classification.
    pub fn risk(&self) -> MigrationRisk {
        self.risk
    }
    /// Existing classification explanation.
    pub fn reason(&self) -> &str {
        &self.reason
    }
    /// Physical table affected, if any.
    pub fn table_name(&self) -> Option<&str> {
        migration_step_table_name(&StepRef::from(&self.step))
    }
    #[cfg(feature = "sqlite")]
    pub(super) fn step(&self) -> &OwnedMigrationStep {
        &self.step
    }
}

/// Immutable owned plan bound to explicit ownership, backend and introspected baseline.
#[derive(Clone, Debug)]
pub struct OwnedPlannedMigration {
    version: String,
    description: String,
    backend: &'static str,
    source_schema_hash: String,
    target_schema_hash: String,
    plan_hash: String,
    ownership: ManagedTableSet,
    steps: Vec<OwnedPlannedMigrationStep>,
    statements: Vec<String>,
    target: OwnedSchemaModel,
    /// Default comparison used to produce the plan; apply rechecks with the same profile.
    #[cfg_attr(not(any(feature = "sqlite", feature = "postgres")), allow(dead_code))]
    equivalence: DefaultEquivalence,
}
fn isolated_sqlite_drop<'a>(
    backend: DatabaseBackend,
    steps: impl IntoIterator<Item = &'a OwnedMigrationStep>,
) -> Option<(&'a str, &'a str)> {
    if backend != DatabaseBackend::Sqlite {
        return None;
    }
    let mut steps = steps.into_iter();
    match (steps.next(), steps.next()) {
        (
            Some(OwnedMigrationStep::DropColumn {
                table_name,
                column_name,
            }),
            None,
        ) => Some((table_name, column_name)),
        _ => None,
    }
}

impl OwnedPlannedMigration {
    /// Host version identifier.
    pub fn version(&self) -> &str {
        &self.version
    }
    /// Human description.
    pub fn description(&self) -> &str {
        &self.description
    }
    /// Selected backend.
    pub fn backend(&self) -> &'static str {
        self.backend
    }
    /// Complete introspected physical baseline hash.
    pub fn source_schema_hash(&self) -> &str {
        &self.source_schema_hash
    }
    /// Existing canonical physical target hash.
    pub fn target_schema_hash(&self) -> &str {
        &self.target_schema_hash
    }
    /// Plan integrity bound to the explicit managed set.
    pub fn plan_hash(&self) -> &str {
        &self.plan_hash
    }
    /// Trusted owned tables.
    pub fn ownership(&self) -> &ManagedTableSet {
        &self.ownership
    }
    /// Classified immutable canonical steps.
    pub fn steps(&self) -> &[OwnedPlannedMigrationStep] {
        &self.steps
    }
    /// Exact statements reviewed by the host.
    pub fn statements(&self) -> &[String] {
        &self.statements
    }
    fn integrity_hash(&self) -> String {
        owned_integrity_hash(
            self.backend,
            &self.version,
            &self.description,
            &self.source_schema_hash,
            &self.target_schema_hash,
            &self.ownership,
            &self.steps,
            &self.statements,
        )
    }

    pub(super) fn validate_apply(
        &self,
        policy: SchemaPolicy,
        backend: &'static str,
        options: &ApplyOptions,
    ) -> Result<(), RuntimeMigrationError> {
        if !policy.allows_application() {
            return Err(rejection(RuntimeMigrationDiagnosticCode::PolicyDenied).into());
        }
        if self.backend != backend
            || self.plan_hash != self.integrity_hash()
            || self.target_schema_hash != self.target.stable_hash()
            || self
                .steps
                .iter()
                .filter_map(OwnedPlannedMigrationStep::table_name)
                .any(|table| !self.ownership.contains(table))
        {
            return Err(rejection(RuntimeMigrationDiagnosticCode::BaselineMismatch).into());
        }
        if options
            .expected_current_schema_hash
            .as_deref()
            .is_some_and(|expected| expected != self.source_schema_hash)
        {
            return Err(rejection(RuntimeMigrationDiagnosticCode::BaselineMismatch).into());
        }
        if backend == "postgres" {
            super::migrations::validate_migration_step_capabilities(
                DatabaseBackend::Postgres,
                self.steps.iter().map(|step| StepRef::from(&step.step)),
            )
            .map_err(|_| rejection(RuntimeMigrationDiagnosticCode::InvalidPhysicalContract))?;
        }
        reject_migration_risks(
            &self.version,
            self.steps
                .iter()
                .map(|step| (step.risk, StepRef::from(&step.step))),
            options,
        )?;
        Ok(())
    }
    #[cfg(feature = "sqlite")]
    pub(super) fn sqlite_column_drop(&self) -> Option<(&str, &str)> {
        (self.backend == "sqlite")
            .then(|| {
                isolated_sqlite_drop(DatabaseBackend::Sqlite, self.steps.iter().map(|s| &s.step))
            })
            .flatten()
    }
    #[cfg(feature = "sqlite")]
    pub(super) fn sqlite_text_primary_key_table(&self) -> Option<String> {
        self.statements
            .iter()
            .filter_map(|sql| super::migrations::sqlite_unique_rebuild::directive(sql))
            .filter_map(Result::ok)
            .find(|directive| directive.tighten_text_primary_key)
            .map(|directive| directive.table)
    }
    #[cfg(feature = "sqlite")]
    pub(super) fn check_sqlite_text_primary_key_target(
        &self,
        current: &OwnedSchemaModel,
    ) -> Result<(), RuntimeMigrationError> {
        let scoped = scoped_current(
            current,
            &self.ownership,
            PlanOptions::managed_tables_only(),
            &self.target,
        );
        let remaining = super::migrations::diff_schema_views_with(
            DatabaseBackend::Sqlite,
            &scoped.borrowed(),
            &self.target.borrowed(),
            self.equivalence,
        );
        if !remaining.is_ok_and(|steps| steps.is_empty()) {
            return Err(rejection(RuntimeMigrationDiagnosticCode::InvalidPhysicalContract).into());
        }
        Ok(())
    }
    #[cfg(feature = "sqlite")]
    pub(super) fn rebuilt_sqlite_tables(&self) -> impl Iterator<Item = &str> {
        self.ownership.tables().filter(|table| {
            let temporary = format!("__graphql_orm_{table}_new");
            let temporary = DatabaseBackend::Sqlite.render_identifier_path(&temporary);
            self.statements.iter().any(|sql| {
                sql.starts_with(&format!("CREATE TABLE {temporary} "))
                    || super::migrations::sqlite_unique_rebuild::directive(sql)
                        .is_some_and(|input| input.is_ok_and(|input| input.table == *table))
            })
        })
    }
    #[cfg(any(feature = "sqlite", feature = "postgres"))]
    pub(super) fn application_metadata(&self) -> MigrationApplicationMetadata {
        MigrationApplicationMetadata {
            backend: self.backend,
            graphql_orm_version: env!("CARGO_PKG_VERSION"),
            source_schema_hash: Some(self.source_schema_hash.clone()),
            target_schema_hash: self.target_schema_hash.clone(),
            plan_hash: self.plan_hash.clone(),
            policy: SchemaPolicy::Managed,
        }
    }
    #[cfg(any(feature = "sqlite", feature = "postgres"))]
    pub(super) fn recorded_version_report(
        &self,
        recorded: bool,
    ) -> crate::Result<Option<AppliedMigrationReport>> {
        super::schema_manager::recorded_version_report(
            &self.version,
            super::schema_manager::RemainingPlanWork {
                migration_steps: self.steps.len(),
                migration_statements: self.statements.len(),
                rls_statements: 0,
                combined_statements: self.statements.len(),
            },
            recorded,
        )
    }
    #[cfg(feature = "postgres")]
    pub(super) fn changes_protected_rls_structure(&self, table: &str) -> bool {
        self.steps.iter().any(|step| match &step.step {
            OwnedMigrationStep::DropTable { table_name }
            | OwnedMigrationStep::DropColumn { table_name, .. }
            | OwnedMigrationStep::AlterColumn { table_name, .. } => table_name == table,
            _ => false,
        })
    }
    #[cfg(any(feature = "sqlite", feature = "postgres"))]
    pub(super) fn check_baseline(
        &self,
        current: &OwnedSchemaModel,
    ) -> Result<(), RuntimeMigrationError> {
        if current.stable_hash() != self.source_schema_hash {
            return Err(rejection(RuntimeMigrationDiagnosticCode::BaselineMismatch).into());
        }
        validate_owned_effects(
            if self.backend == "postgres" {
                DatabaseBackend::Postgres
            } else {
                DatabaseBackend::Sqlite
            },
            current,
            &self.target,
            &self.ownership,
            self.equivalence,
            #[cfg(feature = "sqlite")]
            self.sqlite_column_drop()
                .map(|(table, _)| table)
                .or(self.sqlite_text_primary_key_table().as_deref()),
            #[cfg(not(feature = "sqlite"))]
            None,
        )
        .map_err(Into::into)
    }
}

/// Additional capability; existing backend trait implementations acquire no new requirements.
#[allow(async_fn_in_trait)]
pub trait RuntimeMigrationBackend: OrmBackend {
    /// True only for implemented owned migration lanes.
    const RUNTIME_MIGRATIONS_SUPPORTED: bool = false;
    /// Read the existing canonical physical schema using owned index storage.
    #[doc(hidden)]
    async fn introspect_owned(
        pool: &Self::Pool,
    ) -> Result<OwnedSchemaModel, RuntimeMigrationError> {
        let _ = pool;
        Err(rejection(RuntimeMigrationDiagnosticCode::UnsupportedBackend).into())
    }
    /// Read all physical dependency sources, including ORM infrastructure, without leaks.
    #[doc(hidden)]
    async fn introspect_dependencies(
        pool: &Self::Pool,
    ) -> Result<OwnedSchemaModel, RuntimeMigrationError> {
        let _ = pool;
        Err(rejection(RuntimeMigrationDiagnosticCode::UnsupportedBackend).into())
    }
    /// Validate complete live FK semantics, including external and internal incoming sources.
    #[doc(hidden)]
    async fn validate_owned_dependencies(
        pool: &Self::Pool,
        ownership: &ManagedTableSet,
    ) -> Result<(), RuntimeMigrationError> {
        let _ = (pool, ownership);
        Err(rejection(RuntimeMigrationDiagnosticCode::UnsupportedBackend).into())
    }
    /// Reject live semantics that cannot be safely preserved by owned application.
    #[doc(hidden)]
    async fn validate_owned_plan(
        pool: &Self::Pool,
        plan: &OwnedPlannedMigration,
    ) -> Result<(), RuntimeMigrationError> {
        let _ = (pool, plan);
        Err(rejection(RuntimeMigrationDiagnosticCode::UnsupportedBackend).into())
    }
    /// Guarded application through the existing migration transaction/history engine.
    #[doc(hidden)]
    async fn apply_owned(
        pool: &Self::Pool,
        plan: &OwnedPlannedMigration,
        options: &ApplyOptions,
    ) -> Result<AppliedMigrationReport, RuntimeMigrationError> {
        let _ = (pool, plan, options);
        Err(rejection(RuntimeMigrationDiagnosticCode::UnsupportedBackend).into())
    }
    /// Apply with access to guarantees provided by the database constructor.
    #[doc(hidden)]
    async fn apply_owned_from_database(
        database: &crate::db::Database<Self>,
        plan: &OwnedPlannedMigration,
        options: &ApplyOptions,
    ) -> Result<AppliedMigrationReport, RuntimeMigrationError>
    where
        Self: Sized,
    {
        Self::apply_owned(database.pool(), plan, options).await
    }
}
#[cfg(feature = "_mssql")]
impl RuntimeMigrationBackend for super::MssqlBackend {}
impl RuntimeMigrationBackend for NoDefaultBackend {}

#[cfg(any(feature = "sqlite", feature = "postgres"))]
fn owned_introspection_error(error: sqlx::Error) -> RuntimeMigrationError {
    match error {
        // Catalog semantics rejected by the canonical parser are capability
        // diagnostics; transport/database errors retain their original source.
        sqlx::Error::Protocol(_) | sqlx::Error::ColumnDecode { .. } => {
            rejection(RuntimeMigrationDiagnosticCode::InvalidPhysicalContract).into()
        }
        other => RuntimeMigrationError::Database(other),
    }
}

#[cfg(feature = "sqlite")]
impl RuntimeMigrationBackend for super::SqliteBackend {
    const RUNTIME_MIGRATIONS_SUPPORTED: bool = true;
    async fn introspect_owned(
        pool: &Self::Pool,
    ) -> Result<OwnedSchemaModel, RuntimeMigrationError> {
        super::migrations::introspect_owned_sqlite_schema(pool)
            .await
            .map_err(owned_introspection_error)
    }
    async fn introspect_dependencies(
        pool: &Self::Pool,
    ) -> Result<OwnedSchemaModel, RuntimeMigrationError> {
        Ok(
            super::sqlite_write_lease::with_connection(pool, async |connection| {
                super::migrations::introspect_owned_sqlite_connection_with_internal(
                    connection, true,
                )
                .await
            })
            .await?,
        )
    }
    async fn validate_owned_dependencies(
        pool: &Self::Pool,
        ownership: &ManagedTableSet,
    ) -> Result<(), RuntimeMigrationError> {
        super::sqlite_write_lease::with_connection(pool, async |connection| {
            super::owned_foreign_keys::validate_sqlite(connection, ownership).await
        })
        .await
    }
    async fn validate_owned_plan(
        pool: &Self::Pool,
        plan: &OwnedPlannedMigration,
    ) -> Result<(), RuntimeMigrationError> {
        super::sqlite_write_lease::with_connection(pool, async |connection| {
            super::execution::validate_owned_sqlite_plan(connection, plan).await
        })
        .await
    }
    async fn apply_owned(
        pool: &Self::Pool,
        plan: &OwnedPlannedMigration,
        options: &ApplyOptions,
    ) -> Result<AppliedMigrationReport, RuntimeMigrationError> {
        super::execution::apply_owned_sqlite_migration(pool, plan, options, None).await
    }
    async fn apply_owned_from_database(
        database: &crate::db::Database<Self>,
        plan: &OwnedPlannedMigration,
        options: &ApplyOptions,
    ) -> Result<AppliedMigrationReport, RuntimeMigrationError> {
        super::execution::apply_owned_sqlite_migration(
            database.pool(),
            plan,
            options,
            database.sqlite_keeper_options(),
        )
        .await
    }
}
#[cfg(feature = "postgres")]
impl RuntimeMigrationBackend for super::PostgresBackend {
    const RUNTIME_MIGRATIONS_SUPPORTED: bool = true;
    async fn introspect_owned(
        pool: &Self::Pool,
    ) -> Result<OwnedSchemaModel, RuntimeMigrationError> {
        super::migrations::introspect_owned_postgres_schema(pool)
            .await
            .map_err(owned_introspection_error)
    }
    async fn introspect_dependencies(
        pool: &Self::Pool,
    ) -> Result<OwnedSchemaModel, RuntimeMigrationError> {
        let mut connection = pool.acquire().await?;
        Ok(
            super::migrations::introspect_owned_postgres_connection_with_internal(
                &mut connection,
                true,
            )
            .await?,
        )
    }
    async fn validate_owned_dependencies(
        pool: &Self::Pool,
        ownership: &ManagedTableSet,
    ) -> Result<(), RuntimeMigrationError> {
        let mut connection = pool.acquire().await?;
        super::owned_foreign_keys::validate_postgres(&mut connection, ownership).await
    }
    async fn validate_owned_plan(
        pool: &Self::Pool,
        plan: &OwnedPlannedMigration,
    ) -> Result<(), RuntimeMigrationError> {
        let mut connection = pool.acquire().await?;
        super::execution::validate_owned_postgres_plan(&mut connection, plan).await
    }
    async fn apply_owned(
        pool: &Self::Pool,
        plan: &OwnedPlannedMigration,
        options: &ApplyOptions,
    ) -> Result<AppliedMigrationReport, RuntimeMigrationError> {
        super::execution::apply_owned_postgres_migration(pool, plan, options).await
    }
}

#[cfg(feature = "sqlite")]
impl SchemaManager<'_, super::SqliteBackend> {
    /// Plan an owned migration that explicitly opts one SQLite table into
    /// tightening its single inline `TEXT PRIMARY KEY` to `NOT NULL`.
    ///
    /// The same table may also remove defaults from ordinary non-null columns.
    /// The plan may include ordinary index creation and independent new tables.
    /// Apply via [`Self::apply_owned_migration`] under managed schema policy.
    /// Application verifies the live DDL and rejects existing null keys.
    /// Replan against the same target and version on restart.
    ///
    /// Application checks the acquired connection's main journal mode before
    /// suspending foreign keys and refuses `OFF`. The host must prevent every
    /// connection and pool hook from changing journal mode for the same
    /// database throughout application and cleanup, including after cancellation.
    pub async fn plan_owned_sqlite_text_primary_key_tightening(
        &self,
        version: impl Into<String>,
        description: impl Into<String>,
        target: &OwnedSchemaModel,
        ownership: &ManagedTableSet,
        options: PlanOptions,
        table: &str,
    ) -> Result<OwnedPlannedMigration, RuntimeMigrationError> {
        self.plan_owned_migration_inner(
            version.into(),
            description.into(),
            target,
            ownership,
            super::core::PlanSettings::with_options(options),
            Some(table),
        )
        .await
    }
}

// The only covered non-additive edits are the one nullable TEXT key and
// removing defaults from ordinary non-null columns on its table.
fn sqlite_text_primary_key_tightening(
    steps: &[OwnedMigrationStep],
    table: &str,
) -> Result<bool, RuntimeMigrationDiagnostics> {
    if steps.is_empty() {
        return Ok(false);
    }
    let mut found_key = false;
    for step in steps {
        match step {
            OwnedMigrationStep::AlterColumn {
                table_name,
                before,
                after,
            } if table_name == table => {
                let mut expected = before.clone();
                if before.is_primary_key
                    && before.nullable
                    && before.sql_type.eq_ignore_ascii_case("TEXT")
                    && before.default.is_none()
                    && !found_key
                {
                    expected.nullable = false;
                    found_key = true;
                } else if !before.is_primary_key
                    && !before.is_unique
                    && !before.nullable
                    && before.default.is_some()
                {
                    expected.default = None;
                } else {
                    return Err(rejection(
                        RuntimeMigrationDiagnosticCode::InvalidPhysicalContract,
                    ));
                }
                if expected != *after {
                    return Err(rejection(
                        RuntimeMigrationDiagnosticCode::InvalidPhysicalContract,
                    ));
                }
            }
            OwnedMigrationStep::CreateTable(new)
                if new.foreign_keys.is_empty()
                    && new.search_indexes.is_empty()
                    && !new.append_only => {}
            OwnedMigrationStep::CreateIndex { index, .. }
                if !index.is_unique && !index.is_spatial && index.predicate.is_none() => {}
            _ => {
                return Err(rejection(
                    RuntimeMigrationDiagnosticCode::InvalidPhysicalContract,
                ));
            }
        }
    }
    if !found_key {
        return Err(rejection(
            RuntimeMigrationDiagnosticCode::InvalidPhysicalContract,
        ));
    }
    Ok(true)
}

impl<'db, B: RuntimeMigrationBackend> SchemaManager<'db, B> {
    /// Read-only live validation within explicit table ownership.
    pub async fn validate_owned_schema(
        &self,
        target: &OwnedSchemaModel,
        ownership: &ManagedTableSet,
    ) -> Result<SchemaValidationReport, RuntimeMigrationError> {
        supported::<B>()?;
        if !self.policy().allows_validation() {
            return Err(rejection(RuntimeMigrationDiagnosticCode::PolicyDenied).into());
        }
        target.check_limits(target.limits)?;
        target
            .validate_physical_contract()
            .map_err(|_| rejection(RuntimeMigrationDiagnosticCode::InvalidPhysicalContract))?;
        B::validate_owned_dependencies(self.database.pool(), ownership).await?;
        let current = B::introspect_owned(self.database.pool()).await?;
        validate_owned_effects(
            B::DIALECT,
            &current,
            target,
            ownership,
            DefaultEquivalence::TypedLiteralsV1,
            None,
        )?;
        let scoped = scoped_current(&current, ownership, PlanOptions::strict(), target);
        Ok(validate_schema_views(
            B::DIALECT.name(),
            self.policy(),
            &scoped.borrowed(),
            &target.borrowed(),
        ))
    }
    /// Read-only bounded planning, never creating history tables or changing RLS.
    pub async fn plan_owned_migration(
        &self,
        version: impl Into<String>,
        description: impl Into<String>,
        target: &OwnedSchemaModel,
        ownership: &ManagedTableSet,
        options: PlanOptions,
    ) -> Result<OwnedPlannedMigration, RuntimeMigrationError> {
        self.plan_owned_migration_with_replacements(
            version,
            description,
            target,
            ownership,
            options,
            super::core::PlanSettings::default_replacements(),
        )
        .await
    }

    /// Read-only bounded planning with a scoped allowlist of reviewed opaque
    /// catalog indexes that may be replaced with `DropIndex` + `CreateIndex`.
    pub async fn plan_owned_migration_with_replacements(
        &self,
        version: impl Into<String>,
        description: impl Into<String>,
        target: &OwnedSchemaModel,
        ownership: &ManagedTableSet,
        options: PlanOptions,
        replacements: &super::core::OpaqueIndexReplacements,
    ) -> Result<OwnedPlannedMigration, RuntimeMigrationError> {
        self.plan_owned_migration_inner(
            version.into(),
            description.into(),
            target,
            ownership,
            super::core::PlanSettings::new(options, replacements),
            None,
        )
        .await
    }

    async fn plan_owned_migration_inner(
        &self,
        version: String,
        description: String,
        target: &OwnedSchemaModel,
        ownership: &ManagedTableSet,
        settings: super::core::PlanSettings<'_>,
        sqlite_text_key_table: Option<&str>,
    ) -> Result<OwnedPlannedMigration, RuntimeMigrationError> {
        supported::<B>()?;
        if !self.policy().allows_planning() {
            return Err(rejection(RuntimeMigrationDiagnosticCode::PolicyDenied).into());
        }
        target.check_limits(target.limits)?;
        if super::migrations::table_identifier_conflict(
            B::DIALECT,
            target.tables.iter().map(|table| table.table_name.as_str()),
        )
        .is_some()
        {
            return Err(rejection(RuntimeMigrationDiagnosticCode::TargetCollision).into());
        }
        target
            .validate_physical_contract()
            .map_err(|_| rejection(RuntimeMigrationDiagnosticCode::InvalidPhysicalContract))?;
        if version.trim().is_empty() || version.len() > 256 || description.len() > 4096 {
            return Err(rejection(RuntimeMigrationDiagnosticCode::LimitExceeded).into());
        }
        // Preserve dependency-error precedence for existing plan shapes. Only
        // the isolated SQLite drop can use the exact catalog check instead.
        let dependencies = B::validate_owned_dependencies(self.database.pool(), ownership).await;
        let dependencies = if B::DIALECT == DatabaseBackend::Sqlite {
            dependencies
        } else {
            dependencies?;
            Ok(())
        };
        self.check_search_languages(target).await?;
        let current = match B::introspect_owned(self.database.pool()).await {
            Ok(current) => current,
            Err(error) => return dependencies.and(Err(error)),
        };
        let scoped = scoped_current(&current, ownership, settings.options, target);
        let creates_purge = target.tables.iter().any(|table| {
            table.retention_purge
                && !current
                    .tables
                    .iter()
                    .any(|live| live.table_name == table.table_name)
        });
        let settings = settings.with_sqlite_retention_context(
            super::migrations::sqlite_retention_context::<B>(self.database.pool(), creates_purge)
                .await?,
        );
        let mut physical = super::migrations::build_migration_plan_views_with_settings(
            B::DIALECT,
            &scoped.borrowed(),
            &target.borrowed(),
            DefaultEquivalence::TypedLiteralsV1,
            settings,
        )
        .map_err(|_| rejection(RuntimeMigrationDiagnosticCode::InvalidPhysicalContract))?;
        let sqlite_text_key_table = if let Some(table) = sqlite_text_key_table {
            if !ownership.contains(table) {
                return Err(rejection(RuntimeMigrationDiagnosticCode::OwnershipMismatch).into());
            }
            sqlite_text_primary_key_tightening(&physical.steps, table)?.then_some(table)
        } else {
            None
        };
        let column_drop = isolated_sqlite_drop(B::DIALECT, &physical.steps);
        if column_drop.is_none() {
            dependencies?;
        }
        validate_owned_effects(
            B::DIALECT,
            &current,
            target,
            ownership,
            DefaultEquivalence::TypedLiteralsV1,
            column_drop
                .map(|(table, _)| table)
                .or(sqlite_text_key_table),
        )?;
        if let Some((table, column)) = column_drop {
            let sqlite = DatabaseBackend::Sqlite;
            physical.statements = vec![format!(
                "ALTER TABLE main.{} DROP COLUMN {}",
                sqlite.delimit_raw_identifier(table),
                sqlite.delimit_raw_identifier(column),
            )];
        }
        if sqlite_text_key_table.is_some() {
            use super::migrations::{
                SQLITE_TABLE_REBUILD_PREFIX, SQLITE_TEXT_PRIMARY_KEY_REBUILD_PREFIX,
            };
            let mut rebuilds = physical.statements.iter_mut().filter_map(|sql| {
                let payload = sql.strip_prefix(SQLITE_TABLE_REBUILD_PREFIX)?;
                let directive = format!("{SQLITE_TEXT_PRIMARY_KEY_REBUILD_PREFIX}{payload}");
                Some((sql, directive))
            });
            let Some((statement, directive)) = rebuilds.next() else {
                return Err(
                    rejection(RuntimeMigrationDiagnosticCode::InvalidPhysicalContract).into(),
                );
            };
            if rebuilds.next().is_some() {
                return Err(
                    rejection(RuntimeMigrationDiagnosticCode::InvalidPhysicalContract).into(),
                );
            }
            *statement = directive;
        }
        if B::DIALECT == DatabaseBackend::Postgres {
            let steps = physical.steps.iter().map(StepRef::from).collect::<Vec<_>>();
            if let Some(overlong) = super::migrations::postgres_overlong_identifier(&steps) {
                return Err(
                    RuntimeMigrationDiagnostics(vec![RuntimeMigrationDiagnostic {
                        code: RuntimeMigrationDiagnosticCode::InvalidPhysicalContract,
                        collection: None,
                        subject: Some(overlong.name),
                    }])
                    .into(),
                );
            }
        }
        {
            // A search helper table name that two base tables of the plan
            // share, or that something else in the database already has.
            let steps = physical.steps.iter().map(StepRef::from).collect::<Vec<_>>();
            // The whole target first: two collections that need one helper
            // table, whether or not this plan creates both.
            let conflict = match super::migrations::search_helper_collision_among(
                B::DIALECT,
                target
                    .tables()
                    .iter()
                    .flat_map(|table| &table.search_indexes),
            )
            .or_else(|| super::migrations::search_helper_collision(B::DIALECT, &steps))
            {
                Some(conflict) => Some(conflict),
                None => super::migrations::search_helper_taken::<B>(self.database.pool(), &steps)
                    .await
                    .map_err(RuntimeMigrationError::Database)?,
            };
            if let Some(conflict) = conflict {
                return Err(search_helper_conflict(conflict));
            }
        }
        let limits = target.limits;
        if physical.steps.len() > limits.max_plan_steps
            || physical.statements.len() > limits.max_plan_statements
            || physical
                .statements
                .iter()
                .try_fold(0usize, |sum, sql| sum.checked_add(sql.len()))
                .is_none_or(|size| size > limits.max_plan_bytes)
        {
            return Err(rejection(RuntimeMigrationDiagnosticCode::LimitExceeded).into());
        }
        let steps = physical
            .steps
            .into_iter()
            .map(|step| {
                let prior = match &step {
                    OwnedMigrationStep::SetAppendOnly { table_name, .. } => scoped
                        .tables
                        .iter()
                        .find(|table| &table.table_name == table_name)
                        .map(|table| (table.append_only, table.retention_purge)),
                    _ => None,
                };
                let (risk, reason) =
                    classify_migration_step_context(Some(B::DIALECT), &StepRef::from(&step), prior);
                OwnedPlannedMigrationStep {
                    step,
                    risk,
                    reason: reason.into(),
                }
            })
            .collect();
        let mut plan = OwnedPlannedMigration {
            version,
            description,
            backend: B::DIALECT.name(),
            source_schema_hash: current.stable_hash(),
            target_schema_hash: target.stable_hash(),
            plan_hash: String::new(),
            ownership: ownership.clone(),
            steps,
            statements: physical.statements,
            target: target.clone(),
            equivalence: DefaultEquivalence::TypedLiteralsV1,
        };
        plan.plan_hash = plan.integrity_hash();
        B::validate_owned_plan(self.database.pool(), &plan).await?;
        Ok(plan)
    }
    /// Separate guarded application of an immutable owned plan; never reconciles RLS.
    pub async fn apply_owned_migration(
        &self,
        plan: &OwnedPlannedMigration,
        options: ApplyOptions,
    ) -> Result<AppliedMigrationReport, RuntimeMigrationError> {
        supported::<B>()?;
        plan.validate_apply(self.policy(), B::DIALECT.name(), &options)?;
        if options.dry_run {
            return Ok(AppliedMigrationReport {
                version: plan.version.clone(),
                dry_run: true,
                statements_applied: 0,
                already_applied: false,
            });
        }
        // Checked again against the live database before any statement runs.
        let steps = plan
            .steps
            .iter()
            .map(|step| StepRef::from(&step.step))
            .collect::<Vec<_>>();
        if let Some(conflict) =
            super::migrations::search_helper_taken::<B>(self.database.pool(), &steps)
                .await
                .map_err(RuntimeMigrationError::Database)?
        {
            return Err(search_helper_conflict(conflict));
        }
        B::apply_owned_from_database(self.database, plan, &options).await
    }
    /// Refuse, before any DDL is planned, a runtime search declaration whose
    /// PostgreSQL text search configuration does not exist.
    async fn check_search_languages(
        &self,
        target: &OwnedSchemaModel,
    ) -> Result<(), RuntimeMigrationError> {
        if B::DIALECT != DatabaseBackend::Postgres {
            return Ok(());
        }
        let mut diagnostics = Vec::new();
        let mut checked = BTreeSet::new();
        for table in target.tables() {
            for index in table
                .search_indexes
                .iter()
                .filter(|index| index.readiness_tracked)
            {
                if !checked.insert(index.language.clone()) {
                    continue;
                }
                let rows = B::fetch_rows(
                    self.database.pool(),
                    "SELECT 1 AS present FROM pg_catalog.pg_ts_config WHERE cfgname OPERATOR(pg_catalog.=) $1",
                    &[SqlValue::String(index.language.clone())],
                )
                .await
                .map_err(RuntimeMigrationError::Database)?;
                if rows.is_empty() {
                    diagnostics.push(RuntimeMigrationDiagnostic {
                        code: RuntimeMigrationDiagnosticCode::UnknownSearchLanguage,
                        collection: CollectionId::new(table.table_name.clone()).ok(),
                        subject: Some(index.language.clone()),
                    });
                }
            }
        }
        if diagnostics.is_empty() {
            Ok(())
        } else {
            Err(RuntimeMigrationError::Diagnostics(
                RuntimeMigrationDiagnostics(diagnostics),
            ))
        }
    }

    /// Apply a runtime migration plan, then index existing rows of every
    /// runtime collection whose search storage is still `building`, unless
    /// `search.defer_backfill` leaves that to a host-run
    /// [`backfill_runtime_search`](Self::backfill_runtime_search) job.
    ///
    /// Until its backfill completes, a collection's `search` argument is
    /// refused with `SEARCH_INDEX_NOT_READY`.
    ///
    /// # Errors
    ///
    /// Returns the plan's application error, or a backfill error after the
    /// plan itself was applied.
    pub async fn apply_runtime_migration(
        &self,
        plan: &OwnedPlannedMigration,
        schema: &ValidatedRuntimeSchema,
        options: ApplyOptions,
        search: super::runtime_search::RuntimeSearchApplyOptions,
    ) -> Result<AppliedMigrationReport, RuntimeMigrationError>
    where
        B: super::RuntimeMutationBackend,
    {
        let report = self.apply_owned_migration(plan, options).await?;
        if report.dry_run || search.defer_backfill {
            return Ok(report);
        }
        for collection in schema
            .schema()
            .collections
            .iter()
            .filter(|collection| collection.search.is_some())
        {
            if !self.runtime_search_ready(schema, &collection.id).await? {
                self.backfill_runtime_search(schema, &collection.id, search.backfill)
                    .await?;
            }
        }
        Ok(report)
    }

    /// Verify complete composed incoming dependencies for later single-record runtime writes.
    pub async fn runtime_mutation_environment(
        &self,
        schema: Arc<ValidatedRuntimeSchema>,
        target: &OwnedSchemaModel,
        ownership: &ManagedTableSet,
    ) -> Result<RuntimeMutationEnvironment, RuntimeMigrationError> {
        supported::<B>()?;
        target
            .validate_physical_contract()
            .map_err(|_| rejection(RuntimeMigrationDiagnosticCode::InvalidPhysicalContract))?;
        B::validate_owned_dependencies(self.database.pool(), ownership).await?;
        let current = B::introspect_owned(self.database.pool()).await?;
        validate_owned_effects(
            B::DIALECT,
            &current,
            target,
            ownership,
            DefaultEquivalence::TypedLiteralsV1,
            None,
        )?;
        let scoped = scoped_current(&current, ownership, PlanOptions::strict(), target);
        let matches = |current: &OwnedSchemaModel, target: &OwnedSchemaModel| {
            build_migration_plan_views_with(
                B::DIALECT,
                &current.borrowed(),
                &target.borrowed(),
                DefaultEquivalence::TypedLiteralsV1,
            )
            .is_ok_and(|plan| plan.steps.is_empty())
        };
        if !matches(&scoped, target) {
            return Err(rejection(RuntimeMigrationDiagnosticCode::BaselineMismatch).into());
        }
        let runtime = schema.physical_schema::<B>(RuntimeMigrationLimits::default())?;
        let relevant = OwnedSchemaModel {
            limits: target.limits,
            extensions: runtime.extensions.clone(),
            tables: target
                .tables
                .iter()
                .filter(|table| {
                    runtime
                        .tables
                        .iter()
                        .any(|r| r.table_name == table.table_name)
                })
                .cloned()
                .collect(),
        };
        if relevant.tables.len() != runtime.tables.len()
            || !matches(&runtime, &relevant)
            || !matches(&relevant, &runtime)
        {
            return Err(rejection(RuntimeMigrationDiagnosticCode::InvalidPhysicalContract).into());
        }
        let mut incoming = BTreeMap::<String, Vec<VerifiedRuntimeDependency>>::new();
        // Live dependencies include every system/external source, even reserved infrastructure.
        let dependencies = B::introspect_dependencies(self.database.pool()).await?;
        for table in &dependencies.tables {
            for foreign_key in &table.foreign_keys {
                incoming
                    .entry(foreign_key.target_table.clone())
                    .or_default()
                    .push(VerifiedRuntimeDependency {
                        source_table: table.table_name.clone(),
                        target_table: foreign_key.target_table.clone(),
                        column_pairs: foreign_key.column_pairs.clone(),
                        on_delete: foreign_key.on_delete.clone(),
                    });
            }
        }
        Ok(RuntimeMutationEnvironment {
            backend: B::DIALECT,
            schema,
            physical_baseline_hash: current.stable_hash(),
            ownership: ownership.clone(),
            incoming,
        })
    }
}
fn supported<B: RuntimeMigrationBackend>() -> Result<(), RuntimeMigrationError> {
    if B::RUNTIME_MIGRATIONS_SUPPORTED {
        Ok(())
    } else {
        Err(rejection(RuntimeMigrationDiagnosticCode::UnsupportedBackend).into())
    }
}
fn scoped_current(
    current: &OwnedSchemaModel,
    ownership: &ManagedTableSet,
    options: PlanOptions,
    target: &OwnedSchemaModel,
) -> OwnedSchemaModel {
    OwnedSchemaModel {
        limits: target.limits,
        extensions: current.extensions.clone(),
        tables: current
            .tables
            .iter()
            .filter(|table| {
                ownership.contains(&table.table_name)
                    && (!options.ignore_unmanaged_tables
                        || target
                            .tables
                            .iter()
                            .any(|t| t.table_name == table.table_name))
            })
            .cloned()
            .collect(),
    }
}
/// A fixed-precision decimal column type with explicit precision and scale.
fn decimal_sql_type(sql_type: &str) -> bool {
    let sql_type = sql_type.trim().to_ascii_lowercase();
    ["integer_decimal(", "numeric(", "decimal("]
        .iter()
        .any(|prefix| sql_type.starts_with(prefix))
}
fn validate_owned_effects(
    backend: DatabaseBackend,
    current: &OwnedSchemaModel,
    target: &OwnedSchemaModel,
    ownership: &ManagedTableSet,
    equivalence: DefaultEquivalence,
    verified_sqlite_rebuild_table: Option<&str>,
) -> Result<(), RuntimeMigrationDiagnostics> {
    if target
        .tables
        .iter()
        .any(|table| !ownership.contains(&table.table_name))
    {
        return Err(rejection(RuntimeMigrationDiagnosticCode::OwnershipMismatch));
    }
    for table in &current.tables {
        if let Some(wanted) = target
            .tables
            .iter()
            .find(|t| t.table_name == table.table_name)
        {
            if backend == DatabaseBackend::Postgres {
                for before in &table.columns {
                    if let Some(after) = wanted
                        .columns
                        .iter()
                        .find(|column| column.name == before.name)
                        && !super::migrations::postgres_alter_metadata_supported(before, after)
                    {
                        return Err(rejection(
                            RuntimeMigrationDiagnosticCode::InvalidPhysicalContract,
                        ));
                    }
                }
            }
            if table.primary_keys != wanted.primary_keys {
                return Err(rejection(
                    RuntimeMigrationDiagnosticCode::InvalidPhysicalContract,
                ));
            }
            // A decimal definition change, or a change to or from a decimal, is
            // never applied in place: a SQLite rebuild would copy scaled
            // mantissas unchanged and a PostgreSQL type change rounds when the
            // scale narrows. Hosts add a new field and copy values explicitly.
            for before in &table.columns {
                if let Some(after) = wanted
                    .columns
                    .iter()
                    .find(|column| column.name == before.name)
                    && (decimal_sql_type(&before.sql_type) || decimal_sql_type(&after.sql_type))
                    && !before.sql_type.eq_ignore_ascii_case(&after.sql_type)
                {
                    return Err(rejection(
                        RuntimeMigrationDiagnosticCode::InvalidPhysicalContract,
                    ));
                }
            }
        }
        // Unmanaged incoming dependencies prevent destructive/structural target changes.
        if !ownership.contains(&table.table_name) {
            for foreign_key in &table.foreign_keys {
                if ownership.contains(&foreign_key.target_table)
                    && verified_sqlite_rebuild_table != Some(foreign_key.target_table.as_str())
                {
                    let unchanged = current
                        .tables
                        .iter()
                        .find(|t| t.table_name == foreign_key.target_table)
                        .zip(
                            target
                                .tables
                                .iter()
                                .find(|t| t.table_name == foreign_key.target_table),
                        )
                        .is_some_and(|(before, after)| {
                            before.primary_keys == after.primary_keys
                                && before.columns.len() == after.columns.len()
                                && before.columns.iter().zip(&after.columns).all(
                                    |(before, after)| {
                                        before.name == after.name
                                            && !super::migrations::column_changed_with(
                                                backend,
                                                before,
                                                after,
                                                equivalence,
                                            )
                                    },
                                )
                        });
                    if !unchanged {
                        return Err(rejection(
                            RuntimeMigrationDiagnosticCode::UnmanagedDependency,
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

/// One verified incoming physical FK, including host system tables.
#[derive(Clone, Debug, PartialEq)]
pub struct VerifiedRuntimeDependency {
    /// Owning source table.
    pub source_table: String,
    /// Referenced physical table.
    pub target_table: String,
    /// Ordered source/target members.
    pub column_pairs: Vec<ForeignKeyColumnPairModel>,
    /// Incoming action; mutation engines reject modifying cascades initially.
    pub on_delete: DeletePolicy,
}
/// Immutable schema-bound physical dependency certificate, not another schema IR.
#[derive(Clone, Debug)]
pub struct RuntimeMutationEnvironment {
    backend: DatabaseBackend,
    schema: Arc<ValidatedRuntimeSchema>,
    physical_baseline_hash: String,
    ownership: ManagedTableSet,
    incoming: BTreeMap<String, Vec<VerifiedRuntimeDependency>>,
}
impl RuntimeMutationEnvironment {
    /// Backend which verified this physical dependency certificate.
    pub fn backend(&self) -> DatabaseBackend {
        self.backend
    }
    /// Validated schema pinned by the host generation.
    pub fn schema(&self) -> &Arc<ValidatedRuntimeSchema> {
        &self.schema
    }
    /// Live introspection identity; revalidate if external DDL can bypass the host fence.
    pub fn physical_baseline_hash(&self) -> &str {
        &self.physical_baseline_hash
    }
    /// Explicit ownership supporting this certificate.
    pub fn ownership(&self) -> &ManagedTableSet {
        &self.ownership
    }
    /// Incoming physical FKs, including sources absent from the runtime schema.
    pub fn incoming_dependencies(&self, table: &str) -> &[VerifiedRuntimeDependency] {
        self.incoming.get(table).map(Vec::as_slice).unwrap_or(&[])
    }
}

struct BoundedDefinitionWriter {
    size: usize,
    maximum: usize,
}
impl BoundedDefinitionWriter {
    fn new(maximum: usize) -> Self {
        Self { size: 0, maximum }
    }
    fn count(&mut self, size: usize) -> bool {
        if let Some(total) = self
            .size
            .checked_add(size)
            .filter(|total| *total <= self.maximum)
        {
            self.size = total;
            true
        } else {
            false
        }
    }
}
impl std::io::Write for BoundedDefinitionWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.count(bytes.len()) {
            Ok(bytes.len())
        } else {
            Err(std::io::Error::other("definition limit exceeded"))
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl fmt::Write for BoundedDefinitionWriter {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        if self.count(value.len()) {
            Ok(())
        } else {
            Err(fmt::Error)
        }
    }
}

#[cfg(feature = "owned-planning-replay")]
#[path = "owned_planning_replay/mod.rs"]
mod owned_planning_replay;
#[cfg(feature = "owned-planning-replay")]
pub use owned_planning_replay::{
    OwnedPlanningCaptureError, OwnedPlanningReplayCaptureConsent, OwnedPlanningReplayError,
    OwnedPlanningReplayLimits, OwnedPlanningReplayRecipe, OwnedPlanningReplayWitness,
    VerifiedOwnedPlanningReplay,
};

#[allow(clippy::too_many_arguments)]
fn owned_integrity_hash(
    backend: &'static str,
    version: &str,
    description: &str,
    source_schema_hash: &str,
    target_schema_hash: &str,
    ownership: &ManagedTableSet,
    steps: &[OwnedPlannedMigrationStep],
    statements: &[String],
) -> String {
    let semantic = stable_plan_hash_views(
        backend,
        steps
            .iter()
            .map(|step| (step.risk, StepRef::from(&step.step), step.reason.as_str())),
        statements,
    );
    let canonical = format!(
        "owned-migration-v1|{}|{}|{}|{}|{}|{}",
        version,
        description,
        source_schema_hash,
        target_schema_hash,
        ownership.tables().collect::<Vec<_>>().join(","),
        semantic
    );
    format!("{:016x}", fnv1a64(canonical.as_bytes()))
}

#[cfg(all(test, feature = "owned-planning-replay"))]
pub(super) static REPLAY_OBSERVATIONS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
