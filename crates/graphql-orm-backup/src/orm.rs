//! `graphql-orm` runtime integration behind the `orm` feature.
//!
//! [`OrmBackupAdapter`] bridges the [`graphql_orm::graphql::orm::GraphqlOrmBackupRuntime`]
//! implementation on [`graphql_orm::db::Database`] to this crate's
//! [`GraphqlOrmBackupAdapter`] contract, and [`OrmBackupObjectIndex`] derives a
//! [`BackupObjectIndex`] from one backup-enabled table that records stored
//! object metadata. Host applications supply entity metadata and column names;
//! this module stays free of application domain assumptions.
//!
//! Select the adapter backend with `orm-sqlite`, `orm-postgres` or
//! `orm-postgres-hybrid-tls`.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use graphql_orm::graphql::orm::{
    BackupRestoreExternallyManaged, BackupRow as OrmBackupRow, BackupTableRowSource, BackupValue,
    ColumnBackupPolicy, DatabaseBackend, EntityBackupDescriptor, EntityMetadata,
    GraphqlOrmBackupRuntime, GraphqlOrmSchemaSnapshot, OrmBackend,
    RestoreContext as OrmRestoreContext, RestoreMode as OrmRestoreMode, ensure_sql_write_allowed,
    stable_schema_hash,
};
use graphql_orm_storage::{BlobStore, StorageByteStream};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    BackupByteLimit, BackupCapacityLimits, BackupChangeExport, BackupError, BackupObjectIndex,
    BackupObjectRef, BackupRow, BackupTableExport, BackupTableExportSink, BackupTableExportSource,
    FullExportObjectCollector, GraphqlOrmBackupAdapter, GraphqlOrmBackupSchema, RestoreContext,
    RestoreMetadataValidator, RestoreMode, collect_backup_stream,
};

#[cfg(feature = "orm-sqlite")]
type AdapterBackend = graphql_orm::SqliteBackend;
#[cfg(any(feature = "orm-postgres", feature = "orm-postgres-hybrid-tls"))]
type AdapterBackend = graphql_orm::PostgresBackend;
#[cfg(not(any(
    feature = "orm-sqlite",
    feature = "orm-postgres",
    feature = "orm-postgres-hybrid-tls"
)))]
type AdapterBackend = graphql_orm::DefaultBackend;

type Database = graphql_orm::db::Database<AdapterBackend>;

fn require_orm_backup_restore(database: &Database) -> Result<(), BackupError> {
    if database.backup_restore_is_externally_managed() {
        Err(BackupRestoreExternallyManaged.into())
    } else {
        Ok(())
    }
}

/// [`GraphqlOrmBackupAdapter`] over a `graphql-orm` [`Database`](graphql_orm::db::Database).
///
/// Full export and restore delegate to the `GraphqlOrmBackupRuntime`
/// implementation shipped with `graphql-orm`. Incremental export and restore
/// are unsupported until a change-journal integration lands.
///
/// [`GraphqlOrmBackupAdapter::export_full`] holds its consistent read snapshot
/// transaction open while each table compresses and uploads to the repository
/// (on PostgreSQL this holds back the `xmin`/vacuum horizon across the table
/// uploads; on SQLite in WAL mode it delays checkpoint completion and can allow
/// WAL growth).
///
/// [`GraphqlOrmBackupAdapter::restore_full`] restores every table of the
/// snapshot in one database transaction on PostgreSQL and SQLite. A failure
/// in any table, or in the row-count and row-hash checks that follow the
/// import, rolls the whole restore back and leaves the target as it was, so
/// the restore can be retried without cleanup. The same transaction clears
/// the runtime search index of every restored table and marks it `building`,
/// so search is refused until the host backfills it.
pub struct OrmBackupAdapter {
    database: Arc<Database>,
    entities: Vec<&'static EntityMetadata>,
    migration_version: Option<String>,
    column_policy_overrides: Vec<ColumnPolicyOverride>,
    canonical_journal_keys: bool,
    backup_metadata: BTreeMap<String, String>,
    restore_metadata_validators: Vec<Arc<dyn RestoreMetadataValidator>>,
}

struct ColumnPolicyOverride {
    table_name: String,
    column_name: String,
    policy: ColumnBackupPolicy,
}

impl OrmBackupAdapter {
    /// Creates an adapter over a database and its backup-enabled entities.
    ///
    /// The entity list must match the list used for migrations so exports and
    /// restores cover every application-owned table.
    #[must_use]
    pub fn new(database: Arc<Database>, entities: Vec<&'static EntityMetadata>) -> Self {
        Self {
            database,
            entities,
            migration_version: None,
            column_policy_overrides: Vec::new(),
            canonical_journal_keys: false,
            backup_metadata: BTreeMap::new(),
            restore_metadata_validators: Vec::new(),
        }
    }

    /// Inserts one opaque, namespaced metadata entry that backups produced by
    /// this adapter record in the sealed manifest.
    #[must_use]
    pub fn with_backup_metadata_entry(
        mut self,
        key: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        self.backup_metadata.insert(key.into(), value.into());
        self
    }

    /// Replaces the opaque, namespaced metadata entries that backups produced
    /// by this adapter record in the sealed manifest.
    #[must_use]
    pub fn with_backup_metadata(mut self, metadata: BTreeMap<String, String>) -> Self {
        self.backup_metadata = metadata;
        self
    }

    /// Registers a pre-restore metadata validator enforced before target checks
    /// or row imports run during [`crate::restore_snapshot`].
    #[must_use]
    pub fn with_restore_metadata_validator(
        mut self,
        validator: Arc<dyn RestoreMetadataValidator>,
    ) -> Self {
        self.restore_metadata_validators.push(validator);
        self
    }

    /// Uses the PostgreSQL canonical change journal key format for this adapter.
    ///
    /// Cut over the database with `Database::enable_canonical_change_journal_keys`
    /// first. Start a new full snapshot and checkpoint before producing
    /// incrementals. The adapter refuses a database in the other mode.
    #[cfg(feature = "canonical-journal-keys")]
    #[must_use]
    pub fn with_canonical_change_journal_keys(mut self) -> Self {
        self.canonical_journal_keys = true;
        self
    }

    fn check_journal_key_mode(&self, canonical: bool) -> Result<(), BackupError> {
        if self.canonical_journal_keys != canonical {
            return Err(BackupError::Database {
                message: "backup adapter and database use different change journal key encodings; configure the adapter to match the database and start a new full backup after cutover".into(),
            });
        }
        Ok(())
    }

    /// Overrides the migration version recorded in schema snapshots.
    ///
    /// Without an override the adapter reads the latest applied migration
    /// version from the database schema manager.
    #[must_use]
    pub fn with_migration_version(mut self, migration_version: impl Into<String>) -> Self {
        self.migration_version = Some(migration_version.into());
        self
    }

    /// Overrides one column's backup policy at the adapter level.
    ///
    /// Use this to exclude or redact columns whose database types the
    /// `graphql-orm` export cannot round-trip yet (for example PostGIS
    /// geometry) without editing entity metadata, which would change
    /// migration-planning inputs. Overrides apply to export, restore
    /// validation, restore imports, and the backup schema hash.
    ///
    /// Overrides may only keep or strengthen the metadata policy:
    /// `Include -> Redact -> Exclude`. Attempts to weaken a policy or target
    /// an unknown table/column fail when the adapter next resolves its
    /// descriptors. When a sort-keyed source column is overridden to `Redact`
    /// or `Exclude`, its companion hidden sort-key shadow column is
    /// automatically overridden to `Exclude` so normalized key bytes are never
    /// leaked into backups. Sensitive opaque object references that must remain
    /// in a backup should therefore be declared `Include` in host-reviewed
    /// entity metadata rather than silently overriding `Redact` or `Exclude`.
    #[must_use]
    pub fn with_column_backup_policy(
        mut self,
        table_name: impl Into<String>,
        column_name: impl Into<String>,
        policy: ColumnBackupPolicy,
    ) -> Self {
        self.column_policy_overrides.push(ColumnPolicyOverride {
            table_name: table_name.into(),
            column_name: column_name.into(),
            policy,
        });
        self
    }

    /// Returns the current `graphql-orm` schema snapshot for the configured
    /// entities, with column policy overrides applied to its entity
    /// descriptors.
    ///
    /// Hosts should compare a manifest's schema hash against this snapshot
    /// before destructive restore steps.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError`] if the migration version cannot be read or a
    /// configured column policy override is invalid.
    pub async fn current_schema_snapshot(&self) -> Result<GraphqlOrmSchemaSnapshot, BackupError> {
        self.ensure_backup_restore_allowed()?;
        let migration_version = self.resolve_migration_version().await?;
        let mut snapshot = GraphqlOrmBackupRuntime::schema_snapshot(
            self.database.as_ref(),
            migration_version,
            &self.entities,
        );
        self.apply_column_policy_overrides(&mut snapshot.entities)?;
        let storage = self
            .database
            .canonical_key_storage_identity(&snapshot.entities)
            .await
            .map_err(database_error("read canonical key storage types"))?;
        self.check_journal_key_mode(storage.is_some())?;
        snapshot.schema_hash = stable_schema_hash(&snapshot.entities);
        if let Some(storage) = storage {
            let mut hash = Sha256::new();
            hash.update(snapshot.schema_hash.as_bytes());
            hash.update([0]);
            hash.update(storage.as_bytes());
            let prefix = crate::database::CANONICAL_KEY_SCHEMA_PREFIX;
            snapshot.schema_hash = format!("{prefix}{:x}:{storage}", hash.finalize());
        }
        Ok(snapshot)
    }

    fn apply_column_policy_overrides(
        &self,
        descriptors: &mut [EntityBackupDescriptor],
    ) -> Result<(), BackupError> {
        for policy_override in &self.column_policy_overrides {
            let Some(descriptor) = descriptors
                .iter_mut()
                .find(|descriptor| descriptor.table_name == policy_override.table_name)
            else {
                return Err(invalid_policy_override(
                    policy_override,
                    "table is not a backup-enabled entity",
                ));
            };
            let Some(column) = descriptor
                .columns
                .iter_mut()
                .find(|column| column.column_name == policy_override.column_name)
            else {
                return Err(invalid_policy_override(
                    policy_override,
                    "column is not present in the entity backup descriptor",
                ));
            };
            if policy_rank(policy_override.policy) < policy_rank(column.backup_policy) {
                return Err(invalid_policy_override(
                    policy_override,
                    "override would weaken the effective metadata policy",
                ));
            }
            column.backup_policy = policy_override.policy;
            if matches!(
                policy_override.policy,
                ColumnBackupPolicy::Exclude | ColumnBackupPolicy::Redact
            ) && let Some(entity_meta) = self
                .entities
                .iter()
                .copied()
                .find(|entity| entity.table_name == policy_override.table_name)
                && let Some(shadow_col) = graphql_orm::graphql::orm::__sort_key_shadow_column_for(
                    entity_meta,
                    &policy_override.column_name,
                )
                && let Some(shadow_descriptor) = descriptor
                    .columns
                    .iter_mut()
                    .find(|col| col.column_name == shadow_col)
            {
                shadow_descriptor.backup_policy = ColumnBackupPolicy::Exclude;
            }
        }
        Ok(())
    }

    /// Deletes all rows from every backup-enabled table so an
    /// empty-database restore can run against a previously used database.
    ///
    /// On PostgreSQL the clear runs in a transaction that sets
    /// `graphql_orm.change_journal` to `off`: the change journal's `TRUNCATE`
    /// guard admits only such a transaction, and the clear is not journaled.
    /// Start a new backup chain with a full backup after restoring.
    ///
    /// `RESTRICT` foreign keys are enforced immediately on both backends, so
    /// PostgreSQL clears with one `TRUNCATE ... CASCADE` statement and SQLite
    /// suspends `PRAGMA foreign_keys` on a dedicated connection around a
    /// child-first delete transaction, mirroring the `graphql-orm` migration
    /// executor. Callers own any additional safety checks such as manifest
    /// verification and schema compatibility.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError`] if a column policy override is invalid or any
    /// clear statement or transaction fails.
    pub async fn clear_restore_target(&self) -> Result<(), BackupError> {
        self.ensure_backup_restore_allowed()?;
        ensure_sql_write_allowed().map_err(database_error("clear restore target"))?;
        let mut descriptors = self.descriptors()?;
        descriptors.sort_by(|left, right| {
            right
                .restore_order
                .cmp(&left.restore_order)
                .then_with(|| right.table_name.cmp(&left.table_name))
        });
        let backend = AdapterBackend::DIALECT;

        if backend == DatabaseBackend::Sqlite {
            self.clear_restore_target_without_foreign_keys(&descriptors)
                .await
        } else {
            let tables = descriptors
                .iter()
                .map(|descriptor| quote_table_identifier(&descriptor.table_name))
                .collect::<Vec<_>>()
                .join(", ");
            // A journaled table refuses `TRUNCATE` unless the transaction
            // declares that it writes without journaling, as a restore does.
            let mut tx = self
                .database
                .pool()
                .begin()
                .await
                .map_err(database_error("clear restore target"))?;
            graphql_orm::sqlx::query(&format!(
                "SET LOCAL {} = 'off'",
                graphql_orm::graphql::orm::CHANGE_JOURNAL_SETTING
            ))
            .execute(&mut *tx)
            .await
            .map_err(database_error("suspend change journal"))?;
            graphql_orm::sqlx::query(&format!("TRUNCATE TABLE {tables} CASCADE"))
                .execute(&mut *tx)
                .await
                .map_err(database_error("clear restore target"))?;
            tx.commit()
                .await
                .map_err(database_error("clear restore target commit"))?;
            Ok(())
        }
    }

    async fn clear_restore_target_without_foreign_keys(
        &self,
        descriptors: &[EntityBackupDescriptor],
    ) -> Result<(), BackupError> {
        use graphql_orm::sqlx::Connection as _;

        // Close the connection on drop until foreign keys have been re-enabled
        // and any write transaction has committed or rolled back cleanly, so
        // cancelling this future never returns a connection with foreign keys
        // disabled or an active transaction to the pool.
        struct ForeignKeyLease<DB: graphql_orm::sqlx::Database> {
            connection: Option<graphql_orm::sqlx::pool::PoolConnection<DB>>,
            finished: bool,
        }

        impl<DB: graphql_orm::sqlx::Database> Drop for ForeignKeyLease<DB> {
            fn drop(&mut self) {
                if !self.finished
                    && let Some(connection) = self.connection.as_mut()
                {
                    connection.close_on_drop();
                }
            }
        }

        let mut lease = ForeignKeyLease {
            connection: Some(
                self.database
                    .pool()
                    .acquire()
                    .await
                    .map_err(database_error("clear restore target"))?,
            ),
            finished: false,
        };
        let connection = lease
            .connection
            .as_mut()
            .expect("clear restore target lease owns its connection");
        graphql_orm::sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&mut **connection)
            .await
            .map_err(database_error("suspend foreign keys"))?;

        let (cleared, tx_clean) = match connection
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(database_error("clear restore target"))
        {
            Ok(mut tx) => {
                let deleted = async {
                    for descriptor in descriptors {
                        let sql = format!(
                            "DELETE FROM {}",
                            quote_table_identifier(&descriptor.table_name)
                        );
                        graphql_orm::sqlx::query(&sql)
                            .execute(&mut *tx)
                            .await
                            .map_err(database_error(&format!(
                                "clear restore target table {}",
                                descriptor.table_name
                            )))?;
                    }
                    Ok(())
                }
                .await;
                match deleted {
                    Ok(()) => match tx
                        .commit()
                        .await
                        .map_err(database_error("clear restore target commit"))
                    {
                        Ok(()) => (Ok(()), true),
                        Err(error) => (Err(error), false),
                    },
                    Err(error) => {
                        let rolled_back = tx.rollback().await.is_ok();
                        (Err(error), rolled_back)
                    }
                }
            }
            Err(error) => (Err(error), false),
        };

        // Flush any rollback queued by a dropped transaction (for example after
        // a failed commit) and confirm the connection is out of a transaction
        // before re-enabling foreign keys. If it is clean, keep the connection
        // so caller-built single-connection `sqlite::memory:` pools retain their
        // data; otherwise close it so a stuck depth or broken connection never
        // returns to the pool.
        let tx_clean = if tx_clean {
            true
        } else {
            connection.ping().await.is_ok() && !connection.is_in_transaction()
        };

        let reenabled = if tx_clean {
            graphql_orm::sqlx::query("PRAGMA foreign_keys = ON")
                .execute(&mut **connection)
                .await
                .map(|_| ())
                .map_err(database_error("re-enable foreign keys"))
        } else {
            Ok(())
        };

        if tx_clean && reenabled.is_ok() {
            lease.finished = true;
        } else if let Some(connection) = lease.connection.take() {
            // Never return a connection with foreign keys disabled or an
            // uncertain transaction state to the pool. `close()` retains the
            // pool permit until closing finishes.
            let _ = connection.close().await;
        }

        cleared?;
        reenabled?;
        Ok(())
    }

    fn descriptors(&self) -> Result<Vec<EntityBackupDescriptor>, BackupError> {
        let mut descriptors = self.database.list_backup_entities(&self.entities);
        self.apply_column_policy_overrides(&mut descriptors)?;
        Ok(descriptors)
    }

    async fn resolve_migration_version(&self) -> Result<String, BackupError> {
        if let Some(migration_version) = &self.migration_version {
            return Ok(migration_version.clone());
        }
        Ok(self
            .database
            .schema()
            .current_version()
            .await
            .map_err(database_error("read migration version"))?
            .unwrap_or_else(|| "unversioned".to_string()))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PreflightState {
    NotBegun,
    Begun,
    Finished,
}

struct PreflightLease<DB: graphql_orm::sqlx::Database> {
    connection: Option<graphql_orm::sqlx::pool::PoolConnection<DB>>,
    state: PreflightState,
}

impl<DB: graphql_orm::sqlx::Database> Drop for PreflightLease<DB> {
    fn drop(&mut self) {
        use graphql_orm::sqlx::{Connection as _, TransactionManager as _};

        match self.state {
            PreflightState::Finished => {}
            PreflightState::NotBegun => {
                if let Some(connection) = self.connection.as_mut() {
                    connection.close_on_drop();
                }
            }
            PreflightState::Begun => {
                if let Some(mut connection) = self.connection.take() {
                    tokio::spawn(async move {
                        let clean = connection.ping().await.is_ok()
                            && DB::TransactionManager::get_transaction_depth(&connection) == 0;
                        if !clean {
                            let _ = connection.close().await;
                        }
                    });
                }
            }
        }
    }
}

impl<DB: graphql_orm::sqlx::Database> PreflightLease<DB> {
    async fn begin(&mut self) -> Result<graphql_orm::sqlx::Transaction<'_, DB>, BackupError> {
        use graphql_orm::sqlx::Connection as _;

        let connection = self
            .connection
            .as_mut()
            .expect("preflight lease owns its connection");
        let tx = connection
            .begin()
            .await
            .map_err(database_error("begin target preflight"))?;
        self.state = PreflightState::Begun;
        Ok(tx)
    }

    async fn close_uncertain(mut self) {
        use graphql_orm::sqlx::{Connection as _, TransactionManager as _};

        // Keep `PreflightState::Begun` while probing so cancelling mid-ping runs
        // the drop probe instead of unconditionally closing a healthy connection.
        let clean = match self.connection.as_mut() {
            Some(connection) => {
                connection.ping().await.is_ok()
                    && DB::TransactionManager::get_transaction_depth(connection) == 0
            }
            None => true,
        };
        if clean {
            self.state = PreflightState::Finished;
        } else if let Some(connection) = self.connection.take() {
            let _ = connection.close().await;
        }
    }
}

#[async_trait]
impl GraphqlOrmBackupAdapter for OrmBackupAdapter {
    fn ensure_backup_restore_allowed(&self) -> Result<(), BackupError> {
        require_orm_backup_restore(&self.database)
    }

    fn backup_metadata(&self) -> Result<BTreeMap<String, String>, BackupError> {
        crate::validate_manifest_metadata(&self.backup_metadata)?;
        Ok(self.backup_metadata.clone())
    }

    fn validate_restore_metadata(
        &self,
        metadata: &BTreeMap<String, String>,
    ) -> Result<(), BackupError> {
        for validator in &self.restore_metadata_validators {
            validator.validate_restore_metadata(metadata)?;
        }
        Ok(())
    }

    async fn schema_snapshot(&self) -> Result<GraphqlOrmBackupSchema, BackupError> {
        let snapshot = self.current_schema_snapshot().await?;
        Ok(GraphqlOrmBackupSchema {
            backend: snapshot.backend,
            migration_version: snapshot.migration_version,
            schema_hash: snapshot.schema_hash,
        })
    }

    async fn restore_target_is_empty(&self) -> Result<bool, BackupError> {
        self.ensure_backup_restore_allowed()?;
        let mut lease = PreflightLease {
            connection: Some(
                self.database
                    .pool()
                    .acquire()
                    .await
                    .map_err(database_error("begin target preflight"))?,
            ),
            // On SQLite, SQLx already rolls back a cancelled plain `BEGIN`, so starting in
            // `Begun` lets the drop probe keep caller-built single-connection `sqlite::memory:`
            // pools alive. On PostgreSQL, SQLx increments transaction depth only after `BEGIN`
            // returns, so `NotBegun` closes on drop until `BEGIN` completes.
            state: if AdapterBackend::DIALECT == DatabaseBackend::Sqlite {
                PreflightState::Begun
            } else {
                PreflightState::NotBegun
            },
        };
        let (result, rollback_ok) = {
            let mut tx = lease.begin().await?;
            let result = async {
                if AdapterBackend::DIALECT == DatabaseBackend::Postgres {
                    graphql_orm::sqlx::query("SET LOCAL row_security = off")
                        .execute(&mut *tx)
                        .await
                        .map_err(database_error("disable filtered target reads"))?;
                }
                for descriptor in self.descriptors()? {
                    let sql = format!(
                        "SELECT 1 FROM {} LIMIT 1",
                        quote_table_identifier(&descriptor.table_name)
                    );
                    let row = graphql_orm::sqlx::query(&sql)
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(database_error(&format!(
                            "check emptiness of table {}",
                            descriptor.table_name
                        )))?;
                    if row.is_some() {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            .await;
            let rollback_ok = tx.rollback().await.is_ok();
            (result, rollback_ok)
        };
        if rollback_ok {
            lease.state = PreflightState::Finished;
        } else {
            // Rollback failed (for example after an I/O error where SQLite ended the
            // transaction itself while SQLx's depth stayed at 1). Probe before returning
            // the connection and close it while holding the pool permit if still stuck.
            lease.close_uncertain().await;
        }
        result
    }

    async fn export_full(&self, sink: &mut dyn BackupTableExportSink) -> Result<(), BackupError> {
        self.ensure_backup_restore_allowed()?;
        let mut descriptors = self.descriptors()?;
        descriptors.sort_by(|left, right| {
            left.export_order
                .cmp(&right.export_order)
                .then_with(|| left.table_name.cmp(&right.table_name))
        });

        let mut snapshot = self
            .database
            .begin_consistent_snapshot()
            .await
            .map_err(database_error("begin export snapshot"))?;
        self.check_journal_key_mode(snapshot.canonical_change_journal_start_sequence().is_some())?;
        for descriptor in &descriptors {
            let rows = self
                .database
                .export_table_rows(&mut snapshot, descriptor)
                .await
                .map_err(database_error(&format!(
                    "export table {}",
                    descriptor.table_name
                )))?;
            let table = BackupTableExport {
                table_name: descriptor.table_name.clone(),
                rows: rows
                    .into_iter()
                    .map(crate_row_from_orm)
                    .collect::<Result<Vec<_>, _>>()?,
            };
            sink.write_table(table).await?;
        }
        Ok(())
    }

    async fn export_incremental(
        &self,
        _parent_snapshot_id: Uuid,
    ) -> Result<Vec<BackupChangeExport>, BackupError> {
        self.ensure_backup_restore_allowed()?;
        Err(BackupError::UnsupportedOperation {
            operation: "incremental export requires a graphql-orm change journal integration"
                .to_string(),
        })
    }

    async fn restore_full(
        &self,
        backup_schema: GraphqlOrmBackupSchema,
        source: &mut dyn BackupTableExportSource,
        context: RestoreContext,
    ) -> Result<(), BackupError> {
        self.ensure_backup_restore_allowed()?;
        ensure_sql_write_allowed().map_err(database_error("restore rows"))?;
        let context = orm_restore_context(&context)?;
        let current_snapshot = self.current_schema_snapshot().await?;
        backup_schema
            .ensure_restore_compatible(&current_snapshot.backend, &current_snapshot.schema_hash)?;
        let mut backup_snapshot = current_snapshot.clone();
        backup_snapshot.backend = backup_schema.backend;
        backup_snapshot.migration_version = backup_schema.migration_version;
        backup_snapshot.schema_hash = backup_schema.schema_hash;

        // A second export of a table would silently replace or lose rows.
        let mut seen_tables = std::collections::HashSet::new();
        for table_name in source.table_names() {
            if !seen_tables.insert(table_name.clone()) {
                return Err(BackupError::Database {
                    message: format!("restore export lists table {table_name} more than once"),
                });
            }
        }

        let mut row_source = OrmTableRowSource::new(source);
        let restored = self
            .database
            .restore_backup_rows(
                &backup_snapshot,
                &current_snapshot,
                &mut row_source,
                &context,
            )
            .await;
        if let Some(source_error) = row_source.take_source_error() {
            return Err(source_error);
        }
        restored.map_err(database_error("restore rows"))?;
        Ok(())
    }

    async fn restore_incremental(
        &self,
        _changes: Vec<BackupChangeExport>,
        _context: RestoreContext,
    ) -> Result<(), BackupError> {
        self.ensure_backup_restore_allowed()?;
        ensure_sql_write_allowed().map_err(database_error("restore incremental rows"))?;
        Err(BackupError::UnsupportedOperation {
            operation: "incremental restore requires a graphql-orm change journal integration"
                .to_string(),
        })
    }
}

/// Column names an [`OrmBackupObjectIndex`] reads from an object metadata
/// table.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrmObjectIndexColumns {
    /// Backup-enabled table that records stored object metadata.
    pub table_name: String,
    /// UUID column identifying each object.
    pub object_id_column: String,
    /// Column holding the provider-neutral storage key.
    pub storage_key_column: String,
    /// Column holding the lowercase hex SHA-256 of the object bytes.
    pub sha256_hex_column: String,
    /// Column holding the object size in bytes.
    pub size_bytes_column: String,
    /// Optional column holding the object MIME type.
    pub mime_type_column: Option<String>,
}

/// [`BackupObjectIndex`] over one `graphql-orm` object metadata table plus the
/// application's primary [`BlobStore`].
///
/// Rows whose checksum column does not contain a valid SHA-256 (for example
/// when a hash backfill queue has not caught up) are hashed from the loaded
/// blob stream at listing time, with checked byte counting and no whole-blob
/// collection. Backup verifies recorded checksums against object bytes; recorded
/// sizes are not independently verified and cannot constrain buffered allocation.
/// Full backup instead derives references directly from the supplied exported
/// rows and requires a recorded checksum; live listing backfill is not used.
pub struct OrmBackupObjectIndex {
    database: Arc<Database>,
    entities: Vec<&'static EntityMetadata>,
    columns: OrmObjectIndexColumns,
    store: Arc<dyn BlobStore>,
    buffered_limit: BackupByteLimit,
    object_limit: BackupByteLimit,
}

impl OrmBackupObjectIndex {
    /// Creates an object index over a metadata table and blob store.
    #[must_use]
    pub fn new(
        database: Arc<Database>,
        entities: Vec<&'static EntityMetadata>,
        columns: OrmObjectIndexColumns,
        store: Arc<dyn BlobStore>,
    ) -> Self {
        let defaults = BackupCapacityLimits::default();
        Self {
            database,
            entities,
            columns,
            store,
            buffered_limit: defaults.buffered_bytes,
            object_limit: defaults.object_bytes,
        }
    }

    /// Configures the direct buffered object loader (default 64 MiB per body).
    /// Native streaming and metadata hash backfill do not collect whole objects.
    /// Provider-owned chunks/allocations remain outside this byte limit.
    #[must_use]
    pub fn with_buffered_byte_limit(mut self, limit: BackupByteLimit) -> Self {
        self.buffered_limit = limit;
        self
    }

    /// Configures the maximum object size hashed during live metadata backfill
    /// (default [`BackupCapacityLimits::object_bytes`], which is unbounded).
    /// Declared stream size hints and streamed chunks are checked against this
    /// limit before reading further chunks.
    #[must_use]
    pub fn with_object_byte_limit(mut self, limit: BackupByteLimit) -> Self {
        self.object_limit = limit;
        self
    }

    /// Configures both buffered-read and live-backfill object limits from the
    /// repository's [`BackupCapacityLimits`].
    #[must_use]
    pub fn with_capacity_limits(mut self, limits: BackupCapacityLimits) -> Self {
        self.buffered_limit = limits.buffered_bytes;
        self.object_limit = limits.object_bytes;
        self
    }

    fn object_table_descriptor(&self) -> Result<EntityBackupDescriptor, BackupError> {
        self.database
            .list_backup_entities(&self.entities)
            .into_iter()
            .find(|descriptor| descriptor.table_name == self.columns.table_name)
            .ok_or_else(|| BackupError::Database {
                message: format!(
                    "object index table {} is not a backup-enabled entity",
                    self.columns.table_name
                ),
            })
    }

    async fn object_ref_from_row(
        &self,
        row: &OrmBackupRow,
    ) -> Result<BackupObjectRef, BackupError> {
        let object_id = row_uuid(row, &self.columns.object_id_column)?;
        let storage_key = row_string(row, &self.columns.storage_key_column)?;
        let mime_type = match &self.columns.mime_type_column {
            Some(column) => row_optional_string(row, column),
            None => None,
        };

        let recorded_sha256 = row_optional_string(row, &self.columns.sha256_hex_column);
        let recorded_size = row_optional_i64(row, &self.columns.size_bytes_column);
        let (sha256_hex, size_bytes) = object_metadata_from_store(
            self.store.as_ref(),
            &storage_key,
            recorded_sha256,
            recorded_size,
            self.object_limit,
        )
        .await?;

        Ok(BackupObjectRef {
            object_id,
            storage_key,
            sha256_hex,
            size_bytes,
            mime_type,
        })
    }
}

#[async_trait]
impl BackupObjectIndex for OrmBackupObjectIndex {
    fn ensure_backup_allowed(&self) -> Result<(), BackupError> {
        require_orm_backup_restore(&self.database)
    }

    fn buffered_byte_limit(&self) -> BackupByteLimit {
        self.buffered_limit
    }
    async fn start_full_export_object_collection(
        &self,
    ) -> Result<Box<dyn FullExportObjectCollector>, BackupError> {
        self.ensure_backup_allowed()?;
        Ok(Box::new(OrmFullExportObjectCollector {
            columns: self.columns.clone(),
            seen_table: false,
            objects: Vec::new(),
        }))
    }

    async fn list_objects_for_full_backup(&self) -> Result<Vec<BackupObjectRef>, BackupError> {
        self.ensure_backup_allowed()?;
        let descriptor = self.object_table_descriptor()?;
        let mut snapshot = self
            .database
            .begin_consistent_snapshot()
            .await
            .map_err(database_error("begin object index snapshot"))?;
        let rows = self
            .database
            .export_table_rows(&mut snapshot, &descriptor)
            .await
            .map_err(database_error(&format!(
                "export object index table {}",
                descriptor.table_name
            )))?;
        drop(snapshot);

        let mut objects = Vec::with_capacity(rows.len());
        for row in &rows {
            objects.push(self.object_ref_from_row(row).await?);
        }
        Ok(objects)
    }

    async fn list_objects_for_incremental_backup(
        &self,
        _since_snapshot_id: Uuid,
    ) -> Result<Vec<BackupObjectRef>, BackupError> {
        self.ensure_backup_allowed()?;
        Err(BackupError::UnsupportedOperation {
            operation:
                "incremental object discovery requires a graphql-orm change journal integration"
                    .to_string(),
        })
    }

    async fn load_object(&self, object: &BackupObjectRef) -> Result<Bytes, BackupError> {
        self.ensure_backup_allowed()?;
        load_blob(
            self.store.as_ref(),
            &object.storage_key,
            self.buffered_limit,
        )
        .await
    }

    async fn load_object_stream(
        &self,
        object: &BackupObjectRef,
    ) -> Result<StorageByteStream, BackupError> {
        self.ensure_backup_allowed()?;
        load_blob_stream(self.store.as_ref(), &object.storage_key).await
    }
}

/// Bridges a `graphql-orm-backup` [`BackupTableExportSource`] into
/// `graphql-orm`'s [`BackupTableRowSource`] while retaining the exact typed
/// [`BackupError`] if loading or decoding any table fails.
struct OrmTableRowSource<'a> {
    source: &'a mut dyn BackupTableExportSource,
    source_error: Option<BackupError>,
}

impl<'a> OrmTableRowSource<'a> {
    fn new(source: &'a mut dyn BackupTableExportSource) -> Self {
        Self {
            source,
            source_error: None,
        }
    }

    fn take_source_error(&mut self) -> Option<BackupError> {
        self.source_error.take()
    }
}

impl BackupTableRowSource for OrmTableRowSource<'_> {
    fn table_names(&self) -> Vec<String> {
        self.source.table_names()
    }

    async fn take_table_rows(
        &mut self,
        table_name: &str,
    ) -> graphql_orm::Result<Option<Vec<OrmBackupRow>>> {
        let Some(table) = (match self.source.take_table(table_name).await {
            Ok(table) => table,
            Err(err) => {
                let message = err.to_string();
                self.source_error = Some(err);
                return Err(graphql_orm::sqlx::Error::Protocol(message));
            }
        }) else {
            return Ok(None);
        };
        let rows = match table
            .rows
            .into_iter()
            .map(orm_row_from_crate)
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(rows) => rows,
            Err(err) => {
                let message = err.to_string();
                self.source_error = Some(err);
                return Err(graphql_orm::sqlx::Error::Protocol(message));
            }
        };
        Ok(Some(rows))
    }
}

/// Per-table object-reference collector for [`OrmBackupObjectIndex`].
struct OrmFullExportObjectCollector {
    columns: OrmObjectIndexColumns,
    seen_table: bool,
    objects: Vec<BackupObjectRef>,
}

#[async_trait]
impl FullExportObjectCollector for OrmFullExportObjectCollector {
    async fn visit_table(&mut self, table: &BackupTableExport) -> Result<(), BackupError> {
        if table.table_name != self.columns.table_name {
            return Ok(());
        }
        self.seen_table = true;
        self.objects.reserve(table.rows.len());
        for row in &table.rows {
            let row = orm_row_from_crate(row.clone())?;
            // A missing or redacted checksum cannot establish that the live bytes
            // belong to this snapshot. Require a recorded digest for full backup.
            let digest = row_string(&row, &self.columns.sha256_hex_column)?.to_ascii_lowercase();
            crate::manifest::validate_sha256_hex(&digest).map_err(|_| BackupError::Database {
                message: format!(
                    "object index column {}.{} requires a recorded SHA-256 digest",
                    self.columns.table_name, self.columns.sha256_hex_column
                ),
            })?;
            self.objects.push(BackupObjectRef {
                object_id: row_uuid(&row, &self.columns.object_id_column)?,
                storage_key: row_string(&row, &self.columns.storage_key_column)?,
                sha256_hex: digest,
                size_bytes: row_optional_i64(&row, &self.columns.size_bytes_column)
                    .and_then(|size| u64::try_from(size).ok())
                    .unwrap_or(0),
                mime_type: self
                    .columns
                    .mime_type_column
                    .as_ref()
                    .and_then(|column| row_optional_string(&row, column)),
            });
        }
        Ok(())
    }

    async fn finish(self: Box<Self>) -> Result<Vec<BackupObjectRef>, BackupError> {
        if !self.seen_table {
            return Err(BackupError::Database {
                message: format!(
                    "object index table {} is absent from the full export",
                    self.columns.table_name
                ),
            });
        }
        Ok(self.objects)
    }
}

async fn load_blob_stream(
    store: &dyn BlobStore,
    storage_key: &str,
) -> Result<StorageByteStream, BackupError> {
    Ok(store.get_blob(storage_key).await?.body)
}
async fn load_blob(
    store: &dyn BlobStore,
    storage_key: &str,
    limit: BackupByteLimit,
) -> Result<Bytes, BackupError> {
    collect_backup_stream(load_blob_stream(store, storage_key).await?, limit).await
}
async fn object_metadata_from_store(
    store: &dyn BlobStore,
    storage_key: &str,
    recorded_sha256: Option<String>,
    recorded_size: Option<i64>,
    limit: BackupByteLimit,
) -> Result<(String, u64), BackupError> {
    if let (Some(checksum), Some(size)) = (recorded_sha256, recorded_size)
        && crate::manifest::validate_sha256_hex(&checksum).is_ok()
        && size >= 0
    {
        return Ok((checksum, size as u64));
    }
    crate::backup::hash_object_source(
        load_blob_stream(store, storage_key).await?,
        limit,
        storage_key,
    )
    .await
}

fn crate_row_from_orm(row: OrmBackupRow) -> Result<BackupRow, BackupError> {
    let mut values = serde_json::Map::new();
    for (column, value) in row.values {
        values.insert(column, serde_json::to_value(&value)?);
    }
    Ok(BackupRow {
        table_name: row.table_name,
        primary_key: row.primary_key,
        row_hash: row.row_hash,
        values,
    })
}

fn orm_row_from_crate(row: BackupRow) -> Result<OrmBackupRow, BackupError> {
    let mut values = BTreeMap::new();
    for (column, value) in row.values {
        values.insert(column, serde_json::from_value::<BackupValue>(value)?);
    }
    Ok(OrmBackupRow {
        table_name: row.table_name,
        primary_key: row.primary_key,
        row_hash: row.row_hash,
        values,
    })
}

fn orm_restore_context(context: &RestoreContext) -> Result<OrmRestoreContext, BackupError> {
    if matches!(context.mode, RestoreMode::EmptyDatabase)
        && (!context.disable_policies || !context.disable_change_journal)
    {
        return Err(BackupError::InvalidRestoreContext {
            reason: "applying graphql-orm restore requires administrative policy and change-journal suppression"
                .to_string(),
        });
    }
    let mode = match context.mode {
        RestoreMode::EmptyDatabase => OrmRestoreMode::EmptyDatabase,
        RestoreMode::DryRun => OrmRestoreMode::DryRun,
    };
    Ok(OrmRestoreContext {
        mode,
        disable_policies: context.disable_policies,
        disable_change_journal: context.disable_change_journal,
    })
}

fn policy_rank(policy: ColumnBackupPolicy) -> u8 {
    match policy {
        ColumnBackupPolicy::Include => 0,
        ColumnBackupPolicy::Redact => 1,
        ColumnBackupPolicy::Exclude => 2,
    }
}

fn invalid_policy_override(policy_override: &ColumnPolicyOverride, reason: &str) -> BackupError {
    BackupError::InvalidColumnBackupPolicyOverride {
        table_name: policy_override.table_name.clone(),
        column_name: policy_override.column_name.clone(),
        reason: reason.to_string(),
    }
}

fn row_value<'a>(row: &'a OrmBackupRow, column: &str) -> Result<&'a BackupValue, BackupError> {
    row.values.get(column).ok_or_else(|| BackupError::Database {
        message: format!(
            "object index row {} in table {} is missing column {}",
            row.primary_key, row.table_name, column
        ),
    })
}

fn backup_value_kind_name(value: &BackupValue) -> &'static str {
    match value {
        BackupValue::Null => "Null",
        BackupValue::Bool(_) => "Bool",
        BackupValue::Integer(_) => "Integer",
        BackupValue::Float(_) => "Float",
        BackupValue::Decimal(_) => "Decimal",
        BackupValue::String(_) => "String",
        BackupValue::Uuid(_) => "Uuid",
        BackupValue::Json(_) => "Json",
        BackupValue::Bytes(_) => "Bytes",
    }
}

fn row_uuid(row: &OrmBackupRow, column: &str) -> Result<Uuid, BackupError> {
    match row_value(row, column)? {
        BackupValue::Uuid(value) => Ok(*value),
        BackupValue::String(value) => {
            Uuid::parse_str(value).map_err(|error| BackupError::Database {
                message: format!(
                    "object index column {column} in table {} is not a uuid: {error}",
                    row.table_name
                ),
            })
        }
        other => Err(BackupError::Database {
            message: format!(
                "object index column {column} in table {} has unsupported uuid value type {}",
                row.table_name,
                backup_value_kind_name(other)
            ),
        }),
    }
}

fn row_string(row: &OrmBackupRow, column: &str) -> Result<String, BackupError> {
    match row_value(row, column)? {
        BackupValue::String(value) => Ok(value.clone()),
        other => Err(BackupError::Database {
            message: format!(
                "object index column {column} in table {} has unsupported string value type {}",
                row.table_name,
                backup_value_kind_name(other)
            ),
        }),
    }
}

fn row_optional_string(row: &OrmBackupRow, column: &str) -> Option<String> {
    match row.values.get(column) {
        Some(BackupValue::String(value)) if !value.trim().is_empty() => Some(value.clone()),
        _ => None,
    }
}

fn row_optional_i64(row: &OrmBackupRow, column: &str) -> Option<i64> {
    match row.values.get(column) {
        Some(BackupValue::Integer(value)) => Some(*value),
        _ => None,
    }
}

fn database_error(operation: &str) -> impl Fn(graphql_orm::Error) -> BackupError + '_ {
    move |error| BackupError::Database {
        message: format!("{operation}: {error}"),
    }
}

fn quote_table_identifier(identifier: &str) -> String {
    let backend = AdapterBackend::DIALECT;
    if backend == DatabaseBackend::Postgres {
        backend.render_table_identifier_path(identifier)
    } else {
        quote_identifier(identifier)
    }
}

fn quote_identifier(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

#[cfg(test)]
mod object_stream_capacity_tests {
    use super::*;
    use crate::BackupCapacityLimitKind;
    use futures_util::StreamExt;
    use graphql_orm_storage::{
        BlobBody, BlobListPage, BlobMetadata, BlobPutOptions, BlobWriteOutcome, StorageBackend,
        StorageError,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct ChunkStore {
        hint: u64,
        reads: AtomicUsize,
    }
    #[async_trait]
    impl BlobStore for ChunkStore {
        fn backend(&self) -> StorageBackend {
            StorageBackend::Local
        }
        async fn get_blob(&self, key: &str) -> Result<BlobBody, StorageError> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            Ok(BlobBody {
                key: key.to_string(),
                metadata: None,
                body: StorageByteStream::with_size_hint(
                    Box::pin(futures_util::stream::iter([
                        Ok(Bytes::from_static(b"abc")),
                        Ok(Bytes::from_static(b"def")),
                    ])),
                    self.hint,
                ),
            })
        }
        async fn put_blob(
            &self,
            _: &str,
            _: StorageByteStream,
            _: BlobPutOptions,
        ) -> Result<BlobWriteOutcome, StorageError> {
            panic!("read-only fixture")
        }
        async fn blob_exists(&self, _: &str) -> Result<bool, StorageError> {
            panic!("read-only fixture")
        }
        async fn head_blob(&self, _: &str) -> Result<Option<BlobMetadata>, StorageError> {
            panic!("read-only fixture")
        }
        async fn list_blobs_page(
            &self,
            _: &str,
            _: Option<String>,
            _: usize,
        ) -> Result<BlobListPage, StorageError> {
            panic!("read-only fixture")
        }
        async fn delete_blob(&self, _: &str) -> Result<(), StorageError> {
            panic!("read-only fixture")
        }
    }

    #[cfg(feature = "orm-sqlite")]
    #[tokio::test]
    async fn built_in_index_uses_streaming_backfill_and_configurable_buffered_limit() {
        let pool = graphql_orm::sqlx::SqlitePool::connect("sqlite::memory:")
            .await
            .expect("owned in-memory DB");
        let store = Arc::new(ChunkStore {
            hint: 1,
            reads: AtomicUsize::new(0),
        });
        let index = OrmBackupObjectIndex::new(
            Arc::new(Database::new(pool)),
            Vec::new(),
            OrmObjectIndexColumns {
                table_name: "objects".to_string(),
                object_id_column: "id".to_string(),
                storage_key_column: "key".to_string(),
                sha256_hex_column: "hash".to_string(),
                size_bytes_column: "size".to_string(),
                mime_type_column: None,
            },
            store.clone(),
        )
        .with_buffered_byte_limit(BackupByteLimit::Bytes(4));
        let mut row = OrmBackupRow {
            table_name: "objects".to_string(),
            primary_key: "1".to_string(),
            row_hash: String::new(),
            values: BTreeMap::from([
                ("id".to_string(), BackupValue::Uuid(Uuid::nil())),
                ("key".to_string(), BackupValue::String("owned".to_string())),
            ]),
        };
        let checksum = crate::bytes_sha256_hex(b"abcdef");
        for (hash, size) in [
            (BackupValue::Null, BackupValue::Integer(6)),
            (
                BackupValue::String("invalid".to_string()),
                BackupValue::Integer(6),
            ),
            (BackupValue::String(checksum.clone()), BackupValue::Null),
            (
                BackupValue::String(checksum.clone()),
                BackupValue::Integer(-1),
            ),
        ] {
            row.values.insert("hash".to_string(), hash);
            row.values.insert("size".to_string(), size);
            let reference = index
                .object_ref_from_row(&row)
                .await
                .expect("actual built-in metadata path");
            assert_eq!(reference.sha256_hex, checksum);
            assert_eq!(reference.size_bytes, 6);
        }
        row.values
            .insert("hash".to_string(), BackupValue::String(checksum));
        row.values
            .insert("size".to_string(), BackupValue::Integer(1));
        let understated = index
            .object_ref_from_row(&row)
            .await
            .expect("understated recorded size");
        assert!(matches!(
            index.load_object(&understated).await,
            Err(BackupError::CapacityExceeded { limit_bytes: 4 })
        ));
        let mut body = index
            .load_object_stream(&understated)
            .await
            .expect("native object stream")
            .into_inner();
        let mut size = 0;
        while let Some(chunk) = body.next().await {
            size += chunk.expect("chunk").len();
        }
        assert_eq!(size, 6);
        let reviewed = index.with_buffered_byte_limit(BackupByteLimit::Bytes(6));
        assert_eq!(
            reviewed
                .load_object(&understated)
                .await
                .expect("finite override"),
            b"abcdef"[..]
        );
    }

    #[tokio::test]
    async fn missing_or_invalid_metadata_hashes_stream_without_reserving_huge_hint() {
        let store = ChunkStore {
            hint: u64::MAX,
            reads: AtomicUsize::new(0),
        };
        let checksum = crate::bytes_sha256_hex(b"abcdef");
        for (hash, size) in [
            (None, Some(6)),
            (Some("invalid".to_string()), Some(6)),
            (Some(checksum.clone()), None),
            (Some(checksum.clone()), Some(-1)),
        ] {
            let actual =
                object_metadata_from_store(&store, "owned", hash, size, BackupByteLimit::Unbounded)
                    .await
                    .expect("streamed backfill ignores allocation hint");
            assert_eq!(actual, (checksum.clone(), 6));
        }
        assert_eq!(store.reads.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn understated_metadata_cannot_bypass_buffer_cap_but_native_stream_stays_usable() {
        let store = ChunkStore {
            hint: 1,
            reads: AtomicUsize::new(0),
        };
        let recorded = object_metadata_from_store(
            &store,
            "owned",
            Some(crate::bytes_sha256_hex(b"abcdef")),
            Some(1),
            BackupByteLimit::Unbounded,
        )
        .await
        .expect("valid metadata deferred to backup integrity verification");
        assert_eq!(recorded.1, 1);
        assert_eq!(store.reads.load(Ordering::SeqCst), 0);
        assert!(matches!(
            load_blob(&store, "owned", BackupByteLimit::Bytes(4)).await,
            Err(BackupError::CapacityExceeded { limit_bytes: 4 })
        ));
        let mut stream = load_blob_stream(&store, "owned")
            .await
            .expect("native stream")
            .into_inner();
        let mut observed = 0;
        while let Some(chunk) = stream.next().await {
            observed += chunk.expect("chunk").len();
        }
        assert_eq!(
            observed, 6,
            "streaming remains usable beyond a small buffered cap"
        );
        assert_eq!(
            load_blob(&store, "owned", BackupByteLimit::Bytes(6))
                .await
                .expect("reviewed finite override"),
            b"abcdef"[..]
        );
    }

    #[test]
    fn row_uuid_and_row_string_do_not_format_raw_column_values() {
        let mut values = BTreeMap::new();
        values.insert("secret_int".to_string(), BackupValue::Integer(987_654_321));
        values.insert(
            "secret_json".to_string(),
            BackupValue::Json(serde_json::json!({"token": "CANARY_SECRET_TOKEN"})),
        );
        values.insert(
            "secret_bytes".to_string(),
            BackupValue::Bytes(b"RAW_SECRET_BYTES".to_vec()),
        );
        let row = OrmBackupRow {
            table_name: "documents".to_string(),
            primary_key: "1".to_string(),
            row_hash: "h".to_string(),
            values,
        };

        for (col, forbidden) in [
            ("secret_int", "987654321"),
            ("secret_json", "CANARY_SECRET_TOKEN"),
            ("secret_bytes", "RAW_SECRET_BYTES"),
        ] {
            let uuid_err = row_uuid(&row, col).expect_err("non-uuid must fail");
            let uuid_msg = uuid_err.to_string();
            assert!(
                !uuid_msg.contains(forbidden),
                "row_uuid error leaked raw value ({forbidden}): {uuid_msg}"
            );
            let str_err = row_string(&row, col).expect_err("non-string must fail");
            let str_msg = str_err.to_string();
            assert!(
                !str_msg.contains(forbidden),
                "row_string error leaked raw value ({forbidden}): {str_msg}"
            );
        }
    }

    struct CountingChunkStore {
        polled: Arc<AtomicUsize>,
        chunks: Vec<Bytes>,
        hint: Option<u64>,
    }

    #[async_trait]
    impl BlobStore for CountingChunkStore {
        fn backend(&self) -> StorageBackend {
            StorageBackend::Local
        }
        async fn get_blob(&self, key: &str) -> Result<BlobBody, StorageError> {
            let polled = Arc::clone(&self.polled);
            let chunks = self.chunks.clone();
            let stream = futures_util::stream::unfold(0_usize, move |i| {
                let polled = Arc::clone(&polled);
                let chunks = chunks.clone();
                async move {
                    let chunk = chunks.get(i)?.clone();
                    polled.fetch_add(1, Ordering::SeqCst);
                    Some((Ok(chunk), i + 1))
                }
            });
            let body = match self.hint {
                Some(hint) => StorageByteStream::with_size_hint(Box::pin(stream), hint),
                None => StorageByteStream::new(Box::pin(stream)),
            };
            Ok(BlobBody {
                key: key.to_string(),
                metadata: None,
                body,
            })
        }
        async fn put_blob(
            &self,
            _: &str,
            _: StorageByteStream,
            _: BlobPutOptions,
        ) -> Result<BlobWriteOutcome, StorageError> {
            panic!("read-only fixture")
        }
        async fn blob_exists(&self, _: &str) -> Result<bool, StorageError> {
            panic!("read-only fixture")
        }
        async fn head_blob(&self, _: &str) -> Result<Option<BlobMetadata>, StorageError> {
            panic!("read-only fixture")
        }
        async fn list_blobs_page(
            &self,
            _: &str,
            _: Option<String>,
            _: usize,
        ) -> Result<BlobListPage, StorageError> {
            panic!("read-only fixture")
        }
        async fn delete_blob(&self, _: &str) -> Result<(), StorageError> {
            panic!("read-only fixture")
        }
    }

    #[tokio::test]
    async fn object_metadata_backfill_stops_at_object_limit_without_draining() {
        let many_chunks = vec![Bytes::from_static(b"0123456789"); 100];

        // Case 1: unhinted stream stops as soon as observed bytes cross object_bytes.
        let polled = Arc::new(AtomicUsize::new(0));
        let store = CountingChunkStore {
            polled: Arc::clone(&polled),
            chunks: many_chunks.clone(),
            hint: None,
        };
        let err = object_metadata_from_store(
            &store,
            "objects/oversized.bin",
            None,
            None,
            BackupByteLimit::Bytes(16),
        )
        .await
        .expect_err("oversized live-store backfill must fail");
        assert!(
            matches!(
                err,
                BackupError::BackupCapacityExceeded {
                    limit: BackupCapacityLimitKind::Object,
                    limit_bytes: 16,
                    observed_bytes: 20,
                    ..
                }
            ),
            "expected BackupCapacityExceeded(Object, 16, 20), got {err:?}"
        );
        assert!(
            polled.load(Ordering::SeqCst) <= 2,
            "backfill must stop at limit without draining all 100 chunks, polled={}",
            polled.load(Ordering::SeqCst)
        );

        // Case 2: declared size_hint over the limit fails before polling any chunks.
        let polled_hint = Arc::new(AtomicUsize::new(0));
        let hinted_store = CountingChunkStore {
            polled: Arc::clone(&polled_hint),
            chunks: many_chunks,
            hint: Some(1_000),
        };
        let err = object_metadata_from_store(
            &hinted_store,
            "objects/hinted.bin",
            None,
            None,
            BackupByteLimit::Bytes(16),
        )
        .await
        .expect_err("oversized size_hint must fail before reading chunks");
        assert!(
            matches!(
                err,
                BackupError::BackupCapacityExceeded {
                    limit: BackupCapacityLimitKind::Object,
                    limit_bytes: 16,
                    observed_bytes: 1_000,
                    ..
                }
            ),
            "expected BackupCapacityExceeded(Object, 16, 1000), got {err:?}"
        );
        assert_eq!(
            polled_hint.load(Ordering::SeqCst),
            0,
            "oversized size_hint must not poll stream chunks"
        );

        // Case 3: stream at the exact boundary succeeds.
        let polled_exact = Arc::new(AtomicUsize::new(0));
        let exact_store = CountingChunkStore {
            polled: Arc::clone(&polled_exact),
            chunks: vec![
                Bytes::from_static(b"0123456789"),
                Bytes::from_static(b"abcdef"),
            ],
            hint: Some(16),
        };
        let (digest, size) = object_metadata_from_store(
            &exact_store,
            "objects/exact.bin",
            None,
            None,
            BackupByteLimit::Bytes(16),
        )
        .await
        .expect("exact-boundary backfill must succeed");
        assert_eq!(size, 16);
        assert_eq!(digest, crate::bytes_sha256_hex(b"0123456789abcdef"));
        assert_eq!(polled_exact.load(Ordering::SeqCst), 2);
    }

    #[cfg(feature = "orm-sqlite")]
    #[tokio::test]
    async fn orm_object_index_capacity_limits_bound_live_metadata_backfill() {
        let pool = graphql_orm::sqlx::SqlitePool::connect("sqlite::memory:")
            .await
            .expect("owned in-memory DB");
        let polled = Arc::new(AtomicUsize::new(0));
        let store = Arc::new(CountingChunkStore {
            polled: Arc::clone(&polled),
            chunks: vec![Bytes::from_static(b"0123456789"); 100],
            hint: None,
        });
        let index = OrmBackupObjectIndex::new(
            Arc::new(Database::new(pool)),
            Vec::new(),
            OrmObjectIndexColumns {
                table_name: "objects".to_string(),
                object_id_column: "id".to_string(),
                storage_key_column: "key".to_string(),
                sha256_hex_column: "hash".to_string(),
                size_bytes_column: "size".to_string(),
                mime_type_column: None,
            },
            store,
        )
        .with_capacity_limits(BackupCapacityLimits {
            object_bytes: BackupByteLimit::Bytes(16),
            ..BackupCapacityLimits::default()
        });
        let row = OrmBackupRow {
            table_name: "objects".to_string(),
            primary_key: "1".to_string(),
            row_hash: String::new(),
            values: BTreeMap::from([
                ("id".to_string(), BackupValue::Uuid(Uuid::nil())),
                (
                    "key".to_string(),
                    BackupValue::String("objects/oversized.bin".to_string()),
                ),
                ("hash".to_string(), BackupValue::Null),
                ("size".to_string(), BackupValue::Null),
            ]),
        };

        let err = index
            .object_ref_from_row(&row)
            .await
            .expect_err("row backfill exceeding capacity limit must fail");
        assert!(
            matches!(
                err,
                BackupError::BackupCapacityExceeded {
                    limit: BackupCapacityLimitKind::Object,
                    limit_bytes: 16,
                    observed_bytes: 20,
                    ..
                }
            ),
            "expected BackupCapacityExceeded(Object, 16, 20), got {err:?}"
        );
        assert!(
            polled.load(Ordering::SeqCst) <= 2,
            "OrmBackupObjectIndex backfill must stop at limit without draining all chunks, polled={}",
            polled.load(Ordering::SeqCst)
        );
    }

    #[tokio::test]
    async fn uppercase_recorded_sha256_is_not_accepted_as_canonical_lowercase() {
        let store = ChunkStore {
            hint: 6,
            reads: AtomicUsize::new(0),
        };
        let lower = crate::bytes_sha256_hex(b"abcdef");
        let upper = lower.to_ascii_uppercase();
        let (digest, size) = object_metadata_from_store(
            &store,
            "owned",
            Some(upper),
            Some(6),
            BackupByteLimit::Unbounded,
        )
        .await
        .expect("uppercase digest falls back to live hashing and normalizes");
        assert_eq!(digest, lower);
        assert_eq!(size, 6);
        assert_eq!(
            store.reads.load(Ordering::SeqCst),
            1,
            "uppercase SHA-256 must not bypass canonical lowercase validation"
        );
    }

    #[cfg(feature = "orm-sqlite")]
    #[tokio::test]
    async fn preflight_close_uncertain_cancellation_preserves_raw_in_memory_database() {
        use graphql_orm::sqlx::Connection as _;
        use graphql_orm::sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
        use std::future::Future;
        use std::str::FromStr;
        use std::task::{Context, Poll};

        let pool = SqlitePoolOptions::new()
            .min_connections(1)
            .max_connections(1)
            .test_before_acquire(false)
            .connect_with(
                SqliteConnectOptions::from_str("sqlite::memory:")
                    .unwrap()
                    .foreign_keys(true),
            )
            .await
            .unwrap();
        graphql_orm::sqlx::query("CREATE TABLE preflight_keep (id INTEGER PRIMARY KEY)")
            .execute(&pool)
            .await
            .unwrap();
        graphql_orm::sqlx::query("INSERT INTO preflight_keep (id) VALUES (1)")
            .execute(&pool)
            .await
            .unwrap();

        // Poll `close_uncertain()` once with a noop waker until we observe `Poll::Pending`
        // (guaranteed mid-`ping()` cancellation) and drop it right there, repeating across
        // attempts so scheduling luck cannot skip the mid-ping drop path.
        let mut cancelled = 0usize;
        let waker = graphql_orm::futures::task::noop_waker();
        for attempt in 0..200 {
            let lease = PreflightLease {
                connection: Some(pool.acquire().await.unwrap()),
                state: PreflightState::Begun,
            };
            let mut fut = Box::pin(lease.close_uncertain());
            let mut cx = Context::from_waker(&waker);
            match fut.as_mut().poll(&mut cx) {
                Poll::Pending => {
                    drop(fut);
                    cancelled += 1;
                }
                Poll::Ready(()) => {}
            }

            let kept: i64 = graphql_orm::sqlx::query_scalar("SELECT COUNT(*) FROM preflight_keep")
                .fetch_one(&pool)
                .await
                .unwrap_or_else(|error| {
                    panic!(
                        "caller-built sqlite::memory: lost data when close_uncertain was \
                             cancelled on attempt {attempt}: {error}"
                    )
                });
            assert_eq!(kept, 1);
            let conn = pool.acquire().await.unwrap();
            assert!(
                !conn.is_in_transaction(),
                "connection returned in open transaction after close_uncertain cancel on attempt {attempt}"
            );
            drop(conn);

            if cancelled >= 5 {
                break;
            }
        }
        assert!(
            cancelled >= 1,
            "preflight close_uncertain never hit a mid-ping cancellation point"
        );

        // Also verify a completed `close_uncertain()` keeps the raw in-memory database alive.
        let lease = PreflightLease {
            connection: Some(pool.acquire().await.unwrap()),
            state: PreflightState::Begun,
        };
        lease.close_uncertain().await;
        let kept: i64 = graphql_orm::sqlx::query_scalar("SELECT COUNT(*) FROM preflight_keep")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(kept, 1);
    }
}
