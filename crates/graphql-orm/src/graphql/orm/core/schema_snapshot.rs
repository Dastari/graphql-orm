#![deny(missing_docs)]

use super::super::dialect::DatabaseBackend;
use super::decimal::DecimalDef;
use super::metadata::{BackupValueKind, ColumnBackupPolicy, DeletePolicy, EntityMetadata};
use super::migration_types::{MigrationPlan, MigrationRisk, PlannedMigrationStep};
use super::schema_model::{RlsSchemaModel, SchemaModel, TableModel};

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
/// Backup-relevant description of one entity: its table, key, columns and foreign-key
/// dependencies.
///
/// Only entities with backup enabled have a descriptor. Hosts serialize descriptors into backup
/// manifests.
pub struct EntityBackupDescriptor {
    /// Rust entity type name.
    pub entity_name: String,
    /// Physical table name.
    pub table_name: String,
    /// The first (or only) primary-key column.
    pub primary_key_column: String,
    /// Every primary-key column in key order when the key has more than one column; empty for a
    /// single-column key. Export orders by the whole key and a row's identity encodes all of it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub primary_key_columns: Vec<String>,
    /// Whether this entity's append-only enforcement supports bounded purge.
    #[serde(default)]
    pub retention_purge: bool,
    /// Position in a backup export. Entities with a lower value export first. Defaults to [`Self::restore_order`].
    pub export_order: i32,
    /// Position in a restore. Defaults to ten times the entity's rank in a dependency order that puts referenced tables first; a dependency cycle is cut, not reported.
    pub restore_order: i32,
    /// Every column of the entity, including those a backup policy excludes.
    pub columns: Vec<ColumnBackupDescriptor>,
    /// Foreign keys to other entities that the schema emits.
    pub dependencies: Vec<EntityDependencyDescriptor>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
/// Backup-relevant description of one column.
pub struct ColumnBackupDescriptor {
    /// Physical column name, without identifier quoting.
    pub column_name: String,
    /// Rust field name on the entity.
    pub rust_field_name: String,
    /// Logical value type that selects how a value is read, encoded and bound.
    pub logical_type: BackupValueKind,
    /// Exact storage definition for [`BackupValueKind::Decimal`].
    #[serde(default)]
    pub decimal: Option<DecimalDef>,
    /// Whether the column accepts `NULL`.
    pub nullable: bool,
    /// Whether the column is part of the primary key.
    pub is_primary_key: bool,
    /// Whether the server generates the value.
    pub is_generated: bool,
    /// Whether the column is included, excluded or redacted.
    pub backup_policy: ColumnBackupPolicy,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
/// A foreign key from one entity to another, which constrains restore order.
pub struct EntityDependencyDescriptor {
    /// Rust name of the referenced entity.
    pub entity_name: String,
    /// Table of the referenced entity.
    pub table_name: String,
    /// Referencing column on this entity.
    pub source_column: String,
    /// Referenced column on the target entity.
    pub target_column: String,
    /// Whether the referencing column accepts `NULL`.
    pub nullable: bool,
    /// The key's delete behaviour.
    pub on_delete: DeletePolicy,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
/// The backup-relevant schema of a set of entities, with a hash for drift detection.
pub struct GraphqlOrmSchemaSnapshot {
    /// Backend name, the `Debug` text of the database backend such as `Sqlite`.
    pub backend: String,
    /// Host-supplied migration version label.
    pub migration_version: String,
    /// Descriptors of the backup-enabled entities.
    pub entities: Vec<EntityBackupDescriptor>,
    /// [`stable_schema_hash`] of [`Self::entities`]. A drift check, not a security digest.
    pub schema_hash: String,
}

/// A named schema ABI stage.
///
/// Each stage points at a complete target [`SchemaModel`]. The schema manager
/// can compute a forward plan from the currently applied stage to a later
/// stage.
#[derive(Clone, Debug, PartialEq)]
pub struct SchemaStage {
    /// Unique stage label.
    pub version: String,
    /// Human-readable description of the stage.
    pub description: String,
    /// The complete schema this stage migrates to.
    pub target_schema: SchemaModel,
    /// [`SchemaModel::stable_hash`] of [`Self::target_schema`], computed by [`Self::new`]. It is not recomputed if the schema field is changed afterwards.
    pub target_schema_hash: String,
}

impl SchemaStage {
    /// A stage with the given label, description and target schema, hashing the schema.
    pub fn new(
        version: impl Into<String>,
        description: impl Into<String>,
        target_schema: SchemaModel,
    ) -> Self {
        let target_schema_hash = target_schema.stable_hash();
        Self {
            version: version.into(),
            description: description.into(),
            target_schema,
            target_schema_hash,
        }
    }

    /// Same as [`Self::new`].
    pub fn from_schema_model(
        version: impl Into<String>,
        description: impl Into<String>,
        target_schema: SchemaModel,
    ) -> Self {
        Self::new(version, description, target_schema)
    }

    /// A stage whose target schema is built from entity metadata with [`SchemaModel::from_entities`].
    pub fn from_entities(
        version: impl Into<String>,
        description: impl Into<String>,
        entities: &[&EntityMetadata],
    ) -> Self {
        Self::new(version, description, SchemaModel::from_entities(entities))
    }
}

/// Ordered schema ABI used for automatic forward upgrades.
///
/// Stages are interpreted in vector order. Versions must be unique, and a
/// database can be upgraded only along a known forward path.
#[derive(Clone, Debug, PartialEq)]
pub struct SchemaAbi {
    /// The stages in upgrade order, oldest first.
    pub stages: Vec<SchemaStage>,
}

impl SchemaAbi {
    /// Build an ABI from stages in upgrade order.
    ///
    /// # Errors
    ///
    /// Fails when a stage's target schema violates the physical contract (see
    /// [`SchemaModel::validate_physical_contract`]), when a version is blank, or when two stages
    /// share a version. The order itself is not checked.
    pub fn new(stages: Vec<SchemaStage>) -> crate::Result<Self> {
        let mut seen = std::collections::HashSet::new();
        for stage in &stages {
            stage.target_schema.validate_physical_contract()?;
            if stage.version.trim().is_empty() {
                return Err(sqlx::Error::Protocol(
                    "Schema ABI stage version must not be empty".to_string(),
                ));
            }
            if !seen.insert(stage.version.clone()) {
                return Err(sqlx::Error::Protocol(format!(
                    "Duplicate schema ABI stage version: {}",
                    stage.version
                )));
            }
        }
        Ok(Self { stages })
    }

    /// The last stage, or `None` for an empty ABI.
    pub fn latest(&self) -> Option<&SchemaStage> {
        self.stages.last()
    }

    /// The stage with exactly this version label.
    pub fn stage(&self, version: &str) -> Option<&SchemaStage> {
        self.stages.iter().find(|stage| stage.version == version)
    }

    /// The stages to apply to go from `from_version` to `to_version`.
    ///
    /// With `from_version` of `None` the path starts at the first stage; otherwise it starts after
    /// `from_version`, and an empty path means the database is already at `to_version`.
    ///
    /// # Errors
    ///
    /// Fails when `to_version` or `from_version` is not in the ABI, and when `from_version` is later
    /// than `to_version`, because a schema cannot be downgraded.
    pub fn path(
        &self,
        from_version: Option<&str>,
        to_version: &str,
    ) -> crate::Result<Vec<&SchemaStage>> {
        let to_index = self
            .stages
            .iter()
            .position(|stage| stage.version == to_version)
            .ok_or_else(|| {
                sqlx::Error::Protocol(format!("Unknown target schema ABI version: {to_version}"))
            })?;

        let from_index = match from_version {
            Some(version) => Some(
                self.stages
                    .iter()
                    .position(|stage| stage.version == version)
                    .ok_or_else(|| {
                        sqlx::Error::Protocol(format!(
                            "Current schema ABI version {version} is not present in the ABI"
                        ))
                    })?,
            ),
            None => None,
        };

        if let Some(from_index) = from_index
            && from_index > to_index
        {
            return Err(sqlx::Error::Protocol(format!(
                "Cannot downgrade schema ABI from {} to {}",
                self.stages[from_index].version, to_version
            )));
        }

        let start = from_index.map(|index| index + 1).unwrap_or(0);
        Ok(self.stages[start..=to_index].iter().collect())
    }
}

/// One pending [`SchemaStage`] planned against the live schema or the
/// projected result of the preceding pending stage.
#[derive(Clone, Debug, PartialEq)]
pub struct PlannedSchemaStage {
    /// The stage's version label.
    pub version: String,
    /// The stage's description.
    pub description: String,
    /// Hash of the stage's target schema.
    pub target_schema_hash: String,
    /// The migration steps that bring the source schema to the target.
    pub plan: MigrationPlan,
    /// The live schema restricted to stage-declared tables for the first pending
    /// stage. Later stages use the projected schema, including opaque indexes
    /// preserved by earlier stages.
    pub source_schema: SchemaModel,
}

impl PlannedSchemaStage {
    /// The stage's steps classified for [`MigrationPlan::backend`] against
    /// [`source_schema`](Self::source_schema), as
    /// [`SchemaManager::plan_migration_to_entities`](super::super::SchemaManager::plan_migration_to_entities)
    /// classifies against the live schema.
    ///
    /// Stage application refuses these steps according to [`ApplyOptions`](super::ApplyOptions).
    pub fn steps(&self) -> Vec<PlannedMigrationStep> {
        super::super::migrations::classify_migration_steps_for_backend(
            self.plan.backend,
            &self.plan.steps,
            &self.source_schema,
        )
    }

    /// The highest step risk in this stage, or `None` when it has no steps.
    pub fn highest_risk(&self) -> Option<MigrationRisk> {
        self.steps().into_iter().map(|step| step.risk).max()
    }
}

impl From<&EntityMetadata> for TableModel {
    fn from(value: &EntityMetadata) -> Self {
        super::super::owned_schema::OwnedTableModel::from(value).into_legacy()
    }
}

impl SchemaModel {
    /// Build the schema model that the given entities declare.
    pub fn from_entities(entities: &[&EntityMetadata]) -> Self {
        super::super::owned_schema::OwnedSchemaModel::from_entities(entities).into_legacy()
    }
}

pub(in crate::graphql::orm) fn find_invalid_relation_metadata<'a>(
    entities: &[&'a EntityMetadata],
) -> Option<(
    &'a EntityMetadata,
    &'a super::metadata::RelationMetadata,
    String,
)> {
    entities.iter().find_map(|entity| {
        entity.relations.iter().find_map(|relation| {
            if let Some(error) = relation.key_visibility_length_error() {
                return Some((*entity, relation, error));
            }
            if relation.emit_foreign_key
                && let Some((option, phrase)) = relation.non_public_key_diagnostic_labels()
            {
                return Some((
                    *entity,
                    relation,
                    format!(
                        "relation `{}` combines {option} with emit_foreign_key; set emit_fk = false because a foreign key over {phrase} can reveal whether a target row exists",
                        relation.field_name
                    ),
                ));
            }
            None
        })
    })
}

pub(in crate::graphql::orm) fn validate_static_entity_relations(
    entities: &[&EntityMetadata],
) -> crate::Result<()> {
    if let Some((entity, _relation, message)) = find_invalid_relation_metadata(entities) {
        return Err(sqlx::Error::Protocol(format!(
            "entity `{}` {message}",
            entity.entity_name
        )));
    }
    Ok(())
}

/// Retain the physical name used by backup descriptors for a literal dotted
/// column. The backup engine quotes raw names itself.
fn backup_column_name(name: &str) -> String {
    use super::super::dialect::DatabaseBackend;

    if name.contains('.') {
        for backend in [DatabaseBackend::Postgres, DatabaseBackend::Mssql] {
            if let Some(raw) = backend.delimited_column_name(name) {
                return raw;
            }
        }
    }
    name.to_owned()
}

/// Describe the backup-enabled entities among `entities`.
///
/// Entities with backup disabled are left out. Restore order defaults to a dependency order that puts
/// referenced tables before the tables that reference them; the foreign keys considered are those the
/// schema emits.
pub fn backup_descriptors_from_entities(
    entities: &[&EntityMetadata],
) -> Vec<EntityBackupDescriptor> {
    let entity_table_names = entities
        .iter()
        .map(|entity| (entity.entity_name, entity.table_name))
        .collect::<std::collections::BTreeMap<_, _>>();
    let entity_metadata_by_table = entities
        .iter()
        .map(|entity| (entity.table_name, *entity))
        .collect::<std::collections::BTreeMap<_, _>>();
    let restore_ranks = restore_ranks_from_entities(entities, &entity_table_names);

    entities
        .iter()
        .filter(|entity| entity.backup_enabled)
        .map(|entity| {
            let restore_order = entity
                .backup_restore_order
                .unwrap_or_else(|| restore_ranks.get(entity.table_name).copied().unwrap_or(0) * 10);
            let export_order = entity.backup_export_order.unwrap_or(restore_order);
            let columns = entity
                .fields
                .iter()
                .map(|field| ColumnBackupDescriptor {
                    column_name: backup_column_name(field.name),
                    rust_field_name: field.rust_name.to_string(),
                    logical_type: field.logical_type,
                    decimal: field.decimal,
                    nullable: field.nullable,
                    is_primary_key: field.is_primary_key,
                    is_generated: field.is_generated,
                    backup_policy: field.backup_policy,
                })
                .collect::<Vec<_>>();
            let dependencies = entity
                .relations
                .iter()
                .filter(|relation| relation.emit_foreign_key)
                .map(|relation| {
                    let target_table = entity_table_names
                        .get(relation.target_type)
                        .copied()
                        .unwrap_or(relation.target_type);
                    let target_entity = entity_metadata_by_table
                        .get(target_table)
                        .map(|metadata| metadata.entity_name)
                        .unwrap_or(relation.target_type);
                    let nullable = entity
                        .fields
                        .iter()
                        .find(|field| field.name == relation.source_column)
                        .map(|field| field.nullable)
                        .unwrap_or(false);
                    EntityDependencyDescriptor {
                        entity_name: target_entity.to_string(),
                        table_name: target_table.to_string(),
                        source_column: backup_column_name(relation.source_column),
                        target_column: backup_column_name(relation.target_column),
                        nullable,
                        on_delete: relation.on_delete.clone(),
                    }
                })
                .collect::<Vec<_>>();

            EntityBackupDescriptor {
                entity_name: entity.entity_name.to_string(),
                table_name: entity.table_name.to_string(),
                primary_key_column: backup_column_name(entity.primary_key),
                primary_key_columns: if entity.primary_keys.len() > 1 {
                    entity
                        .primary_keys
                        .iter()
                        .map(|name| backup_column_name(name))
                        .collect()
                } else {
                    Vec::new()
                },
                retention_purge: entity.retention_policy.is_some(),
                export_order,
                restore_order,
                columns,
                dependencies,
            }
        })
        .collect()
}

impl EntityBackupDescriptor {
    /// The primary-key columns in key order: `primary_key_columns`, or the single
    /// `primary_key_column`.
    pub fn key_columns(&self) -> Vec<&str> {
        if self.primary_key_columns.is_empty() {
            vec![self.primary_key_column.as_str()]
        } else {
            self.primary_key_columns
                .iter()
                .map(String::as_str)
                .collect()
        }
    }
}

/// Snapshot the backup-relevant schema of `entities` for `backend`, with `migration_version` recorded
/// as given and the hash computed from the descriptors.
pub fn schema_snapshot_from_entities(
    backend: DatabaseBackend,
    migration_version: impl Into<String>,
    entities: &[&EntityMetadata],
) -> GraphqlOrmSchemaSnapshot {
    let entities = backup_descriptors_from_entities(entities);
    let schema_hash = stable_schema_hash(&entities);
    GraphqlOrmSchemaSnapshot {
        backend: format!("{backend:?}"),
        migration_version: migration_version.into(),
        entities,
        schema_hash,
    }
}

/// A stable fingerprint of backup descriptors, as 16 lowercase hexadecimal digits.
///
/// The input is order-independent: entities and columns are sorted by table and column name. It covers
/// identity, keys, retention support, column types, nullability and policies, and dependencies, but not
/// export or restore order. The hash is 64-bit FNV-1a: it detects accidental schema drift and is not a
/// cryptographic digest, so do not use it to authenticate a backup.
pub fn stable_schema_hash(entities: &[EntityBackupDescriptor]) -> String {
    let mut canonical = String::new();
    let mut entities = entities.iter().collect::<Vec<_>>();
    entities.sort_by(|left, right| left.table_name.cmp(&right.table_name));

    for entity in entities {
        canonical.push_str("entity:");
        canonical.push_str(&entity.entity_name);
        canonical.push('|');
        canonical.push_str(&entity.table_name);
        canonical.push('|');
        canonical.push_str(&entity.primary_key_column);
        // Omitted for single-column keys, so their schema hashes are unchanged.
        if !entity.primary_key_columns.is_empty() {
            canonical.push_str("|key:");
            canonical.push_str(&entity.primary_key_columns.join(","));
        }
        if entity.retention_purge {
            canonical.push_str("|retention_purge");
        }
        canonical.push('\n');

        let mut columns = entity.columns.iter().collect::<Vec<_>>();
        columns.sort_by(|left, right| left.column_name.cmp(&right.column_name));
        for column in columns {
            canonical.push_str("column:");
            canonical.push_str(&column.column_name);
            canonical.push('|');
            canonical.push_str(&column.rust_field_name);
            canonical.push('|');
            canonical.push_str(column.logical_type.as_schema_str());
            if let Some(decimal) = column.decimal {
                canonical.push('|');
                canonical.push_str(&decimal.precision().to_string());
                canonical.push(':');
                canonical.push_str(&decimal.scale().to_string());
            }
            canonical.push('|');
            canonical.push_str(if column.nullable {
                "nullable"
            } else {
                "not_null"
            });
            canonical.push('|');
            canonical.push_str(if column.is_primary_key {
                "pk"
            } else {
                "not_pk"
            });
            canonical.push('|');
            canonical.push_str(if column.is_generated {
                "generated"
            } else {
                "not_generated"
            });
            canonical.push('|');
            canonical.push_str(match column.backup_policy {
                ColumnBackupPolicy::Include => "include",
                ColumnBackupPolicy::Exclude => "exclude",
                ColumnBackupPolicy::Redact => "redact",
            });
            canonical.push('\n');
        }

        let mut dependencies = entity.dependencies.iter().collect::<Vec<_>>();
        dependencies.sort_by(|left, right| {
            (
                &left.table_name,
                &left.source_column,
                &left.target_column,
                &left.on_delete,
            )
                .cmp(&(
                    &right.table_name,
                    &right.source_column,
                    &right.target_column,
                    &right.on_delete,
                ))
        });
        for dependency in dependencies {
            canonical.push_str("dependency:");
            canonical.push_str(&dependency.table_name);
            canonical.push('|');
            canonical.push_str(&dependency.source_column);
            canonical.push('|');
            canonical.push_str(&dependency.target_column);
            canonical.push('|');
            canonical.push_str(if dependency.nullable {
                "nullable"
            } else {
                "not_null"
            });
            canonical.push('|');
            canonical.push_str(dependency.on_delete.as_sql());
            canonical.push('\n');
        }
    }

    format!("{:016x}", fnv1a64(canonical.as_bytes()))
}

/// A stable fingerprint of a schema model, as 16 lowercase hexadecimal digits.
///
/// It is order-independent for tables and columns and uses the same non-cryptographic 64-bit FNV-1a
/// as [`stable_schema_hash`], so it detects drift but does not authenticate a schema.
pub fn stable_schema_model_hash(schema: &SchemaModel) -> String {
    super::super::owned_schema::stable_schema_view_hash(
        &super::super::owned_schema::SchemaRef::from(schema),
    )
}

/// Compute the stable hash used for generated RLS schema models.
///
/// The hash is order-independent for entities and operation policies, making it
/// suitable for plan metadata and drift checks.
pub fn stable_rls_schema_hash(schema: &RlsSchemaModel) -> String {
    let mut canonical = String::new();
    let mut entities = schema.entities.iter().collect::<Vec<_>>();
    entities.sort_by(|left, right| left.table_name.cmp(right.table_name));

    for entity in entities {
        canonical.push_str("rls_table:");
        canonical.push_str(entity.entity_name);
        canonical.push('|');
        canonical.push_str(entity.table_name);
        canonical.push('|');
        canonical.push_str(if entity.force { "force" } else { "enable" });
        canonical.push('\n');

        let mut policies = entity.policies.iter().collect::<Vec<_>>();
        policies.sort_by_key(|left| left.operation);
        for policy in policies {
            canonical.push_str("policy:");
            canonical.push_str(policy.operation.as_str());
            canonical.push('|');
            canonical.push_str(policy.predicate.unwrap_or(""));
            canonical.push('|');
            canonical.push_str(policy.scope.unwrap_or(""));
            canonical.push('|');
            canonical.push_str(policy.tenant_column.unwrap_or(""));
            canonical.push('|');
            canonical.push_str(policy.owner_column.unwrap_or(""));
            canonical.push('\n');
        }
    }

    format!("{:016x}", fnv1a64(canonical.as_bytes()))
}

impl BackupValueKind {
    /// The lowercase name used when this kind enters a schema hash, such as `date_time`.
    pub fn as_schema_str(self) -> &'static str {
        match self {
            BackupValueKind::Null => "null",
            BackupValueKind::Bool => "bool",
            BackupValueKind::Integer => "integer",
            BackupValueKind::Float => "float",
            BackupValueKind::Decimal => "decimal",
            BackupValueKind::String => "string",
            BackupValueKind::Uuid => "uuid",
            BackupValueKind::Json => "json",
            BackupValueKind::Bytes => "bytes",
            BackupValueKind::DateTime => "date_time",
        }
    }
}

fn restore_ranks_from_entities(
    entities: &[&EntityMetadata],
    entity_table_names: &std::collections::BTreeMap<&'static str, &'static str>,
) -> std::collections::BTreeMap<&'static str, i32> {
    fn visit(
        table_name: &'static str,
        tables: &std::collections::BTreeMap<&'static str, &EntityMetadata>,
        entity_table_names: &std::collections::BTreeMap<&'static str, &'static str>,
        visiting: &mut std::collections::BTreeSet<&'static str>,
        visited: &mut std::collections::BTreeSet<&'static str>,
        ordered: &mut Vec<&'static str>,
    ) {
        if visited.contains(table_name) || visiting.contains(table_name) {
            return;
        }
        let Some(entity) = tables.get(table_name) else {
            return;
        };

        visiting.insert(table_name);
        for relation in entity
            .relations
            .iter()
            .filter(|relation| relation.emit_foreign_key)
        {
            let target_table = entity_table_names
                .get(relation.target_type)
                .copied()
                .unwrap_or(relation.target_type);
            if tables.contains_key(target_table) {
                visit(
                    target_table,
                    tables,
                    entity_table_names,
                    visiting,
                    visited,
                    ordered,
                );
            }
        }
        visiting.remove(table_name);
        visited.insert(table_name);
        ordered.push(table_name);
    }

    let tables = entities
        .iter()
        .filter(|entity| entity.backup_enabled)
        .map(|entity| (entity.table_name, *entity))
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut ordered = Vec::new();
    let mut visiting = std::collections::BTreeSet::new();
    let mut visited = std::collections::BTreeSet::new();
    for table_name in tables.keys() {
        visit(
            table_name,
            &tables,
            entity_table_names,
            &mut visiting,
            &mut visited,
            &mut ordered,
        );
    }

    ordered
        .into_iter()
        .enumerate()
        .map(|(index, table_name)| (table_name, index as i32))
        .collect()
}

pub(crate) fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}
