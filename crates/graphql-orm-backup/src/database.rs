use std::collections::BTreeMap;

use async_trait::async_trait;
use serde_json::Value;
use uuid::Uuid;

use crate::{BackupError, RestoreContext};

// Tagged schema identities are persisted in authenticated manifests. Keep
// the prefix recognisable even in builds that cannot compact these chains.
pub(crate) const CANONICAL_KEY_SCHEMA_PREFIX: &str = "pg-canonical-keys-v1:";

/// Per-table streaming sink passed to [`GraphqlOrmBackupAdapter::export_full`].
///
/// Implementations consume one exported table at a time (for example, deriving
/// object references, compressing to JSONL+zstd, and uploading to the
/// repository) so full backup only holds a single table's rows in memory.
/// Built-in sinks poison on their first failure or cancelled/dropped
/// `write_table` future and reject subsequent writes;
/// [`crate::create_full_backup`] and [`crate::plan_full_backup`] also fail
/// closed if `export_full` swallows a sink error or drops a `write_table`
/// future before completion and returns `Ok(())`.
#[async_trait]
pub trait BackupTableExportSink: Send {
    /// Accepts one table's full export from the consistent snapshot.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError`] if the table fails validation, exceeds capacity
    /// limits, is cancelled, or cannot be written.
    async fn write_table(&mut self, table: BackupTableExport) -> Result<(), BackupError>;
}

#[async_trait]
impl BackupTableExportSink for Vec<BackupTableExport> {
    async fn write_table(&mut self, table: BackupTableExport) -> Result<(), BackupError> {
        self.push(table);
        Ok(())
    }
}

/// Per-table streaming source passed to [`GraphqlOrmBackupAdapter::restore_full`].
///
/// Adapters request each table on demand in their required foreign-key restore
/// order via [`Self::take_table`], allowing the repository to stream, verify,
/// and decode one table payload at a time while keeping the database restore
/// inside a single atomic write transaction.
#[async_trait]
pub trait BackupTableExportSource: Send {
    /// Returns the table names available in this full export, in manifest or
    /// source order.
    fn table_names(&self) -> Vec<String>;

    /// Loads and returns the export for `table_name`, or `Ok(None)` if this
    /// source has no payload for `table_name`.
    ///
    /// Each table may be taken at most once; subsequent requests for the same
    /// table return `Ok(None)`.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError`] if reading, verifying, decompressing, or
    /// decoding the table payload fails, or if capacity limits or cancellation
    /// stop the restore.
    async fn take_table(
        &mut self,
        table_name: &str,
    ) -> Result<Option<BackupTableExport>, BackupError>;
}

#[async_trait]
impl BackupTableExportSource for Vec<BackupTableExport> {
    fn table_names(&self) -> Vec<String> {
        self.iter().map(|table| table.table_name.clone()).collect()
    }

    async fn take_table(
        &mut self,
        table_name: &str,
    ) -> Result<Option<BackupTableExport>, BackupError> {
        if let Some(position) = self.iter().position(|table| table.table_name == table_name) {
            Ok(Some(self.remove(position)))
        } else {
            Ok(None)
        }
    }
}

#[async_trait]
/// Database integration contract used by backup and restore operations.
pub trait GraphqlOrmBackupAdapter: Send + Sync {
    /// Check whether the database permits backup and restore before touching
    /// it or the repository. The default permits both.
    ///
    /// # Errors
    ///
    /// Returns a refusal when the adapter is configured to disallow backup
    /// and restore. Implementations must perform this check without I/O.
    fn ensure_backup_restore_allowed(&self) -> Result<(), BackupError> {
        Ok(())
    }

    /// Returns opaque, namespaced key/value metadata to record in manifests
    /// produced from this adapter.
    ///
    /// Delegating wrappers must forward this method explicitly so inner
    /// metadata is never silently dropped. Implementations with no adapter
    /// metadata should return `Ok(BTreeMap::new())`.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError::InvalidManifestMetadata`] if adapter-configured
    /// metadata violates key, value, or size bounds.
    fn backup_metadata(&self) -> Result<BTreeMap<String, String>, BackupError>;

    /// Validates authenticated manifest metadata during restore preflight,
    /// before checking target emptiness or importing any rows.
    ///
    /// Delegating wrappers must forward this method explicitly so inner
    /// preflight validators are never silently dropped. Implementations with
    /// no adapter-level metadata validation should return `Ok(())`.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError::RestoreMetadataRejected`] (or another
    /// [`BackupError`]) to refuse the restore before any writes occur.
    fn validate_restore_metadata(
        &self,
        metadata: &BTreeMap<String, String>,
    ) -> Result<(), BackupError>;

    /// Returns backup-relevant schema metadata.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError`] if the adapter cannot read schema metadata.
    async fn schema_snapshot(&self) -> Result<GraphqlOrmBackupSchema, BackupError>;

    /// Returns whether the restore target currently has no rows.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError`] if the adapter cannot determine target
    /// emptiness. The default implementation returns
    /// [`BackupError::UnsupportedOperation`] so restore adapters must opt in
    /// explicitly.
    async fn restore_target_is_empty(&self) -> Result<bool, BackupError> {
        Err(BackupError::UnsupportedOperation {
            operation: "restore target emptiness check".to_string(),
        })
    }

    /// Exports all backup-enabled tables in one consistent database snapshot,
    /// streaming one table at a time into `sink`.
    ///
    /// Implementations must use a snapshot transaction (or equivalent host
    /// quiescence) covering every table, and fail if that guarantee is unavailable.
    /// Because `sink.write_table` compresses and uploads each table before
    /// returning, the export read snapshot remains open across table uploads.
    /// Object metadata tables must be included in this same export. Reject
    /// exports whose rows would be omitted by row-visibility policies; this
    /// contract provides no policy-filtered full-export mode.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError`] if the adapter cannot export table rows or if
    /// `sink.write_table` returns an error. Swallowing a sink error or dropping
    /// a `write_table` future before completion and returning `Ok(())` still
    /// fails closed in backup orchestration.
    async fn export_full(&self, sink: &mut dyn BackupTableExportSink) -> Result<(), BackupError>;

    /// Exports changed rows and tombstones since a reliable parent checkpoint,
    /// captured in one consistent database snapshot or under host quiescence.
    /// Include sufficient object metadata from that same snapshot for every
    /// new/changed reference, even when its metadata row otherwise did not change.
    /// The object index derives references and recorded digests from this export;
    /// a second live lookup cannot complete an incomplete export. Fail if these
    /// guarantees or an unfiltered export cannot be provided.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError`] if incremental export is unavailable or fails.
    async fn export_incremental(
        &self,
        parent_snapshot_id: Uuid,
    ) -> Result<Vec<BackupChangeExport>, BackupError>;

    /// Restores a full table export by streaming one table at a time from
    /// `source`.
    ///
    /// `backup_schema` is the schema identity recorded by the source manifest.
    /// Implementations must reject an incompatible target before importing
    /// rows and must consume every table reported by `source.table_names()`
    /// before returning `Ok(())`. Full and incremental restore calls are
    /// separate stages; orchestration does not promise a transaction across
    /// them. Document whether a failed call rolls back its own work, and
    /// require a fresh staging target otherwise.
    /// `OrmBackupAdapter` (with the `orm` feature) restores all tables in one
    /// transaction on PostgreSQL and SQLite, requesting each table in its
    /// foreign-key restore order so only one table's rows are held in memory at
    /// a time. Because `source.take_table` runs decompression, `decompressed_bytes`
    /// and `stage_bytes` capacity checks, JSON decoding, and manifest row-count
    /// verification lazily per table (while stored-size and SHA-256 checksum
    /// verification still run up front before any write), a failure in a later
    /// table arrives after earlier tables have already been handed to
    /// `restore_full`. `OrmBackupAdapter` rolls back atomically on PostgreSQL
    /// and SQLite; custom host adapters that do not wrap `restore_full` in a
    /// single write transaction lose pre-apply buffering for those checks and
    /// must roll back or clean up the staging target externally. An adapter
    /// that cannot restore in one transaction (a host-written SQL Server
    /// adapter, for example) should exclude readers and writers for the
    /// duration of the restore and leave a marker that survives a crash;
    /// `graphql-orm` provides both for SQL Server.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError`] if the adapter cannot import the rows into the
    /// target database or if `source.take_table` returns an error.
    async fn restore_full(
        &self,
        backup_schema: GraphqlOrmBackupSchema,
        source: &mut dyn BackupTableExportSource,
        context: RestoreContext,
    ) -> Result<(), BackupError>;

    /// Restores incremental changes.
    ///
    /// An error may follow partial application unless the adapter explicitly
    /// provides rollback. Orchestration reports this uncertainty and never
    /// automatically retries or rolls back earlier successful stages.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError`] if incremental restore is unavailable or fails.
    async fn restore_incremental(
        &self,
        changes: Vec<BackupChangeExport>,
        context: RestoreContext,
    ) -> Result<(), BackupError>;
}

/// Schema metadata captured in backup manifests.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphqlOrmBackupSchema {
    /// Database backend identifier, such as `sqlite` or `postgres`.
    pub backend: String,
    /// Application/ORM migration version.
    pub migration_version: String,
    /// Stable schema hash.
    pub schema_hash: String,
}

// This layout is part of the authenticated schema identity string. It
// contains schema identifiers and type metadata only, never key values.
fn canonical_schema_parts(identity: &str) -> Option<(&str, &str)> {
    identity
        .strip_prefix(CANONICAL_KEY_SCHEMA_PREFIX)?
        .split_once(':')
}

pub(crate) fn canonical_key_storage_mismatch(expected: &str, actual: &str) -> Option<BackupError> {
    type KeyLayout = Vec<(String, String, (i64, i32))>;
    let parse = |identity| {
        let (_, layout) = canonical_schema_parts(identity)?;
        let keys = serde_json::from_str::<KeyLayout>(layout).ok()?;
        Some(
            keys.into_iter()
                .map(|(table, column, storage)| ((table, column), storage))
                .collect::<std::collections::BTreeMap<_, _>>(),
        )
    };
    let expected = parse(expected)?;
    let actual = parse(actual)?;
    if expected.keys().ne(actual.keys()) {
        return None;
    }
    let ((table_name, column_name), _) = expected
        .into_iter()
        .find(|(key, storage)| actual.get(key) != Some(storage))?;
    Some(BackupError::CanonicalKeyStorageMismatch {
        table_name,
        column_name,
    })
}

fn schema_hash_for_diagnostic(identity: &str) -> String {
    canonical_schema_parts(identity).map_or_else(
        || identity.into(),
        |(hash, _)| format!("{CANONICAL_KEY_SCHEMA_PREFIX}{hash}"),
    )
}

impl GraphqlOrmBackupSchema {
    pub(crate) fn ensure_restore_compatible(
        &self,
        target_backend: &str,
        target_schema_hash: &str,
    ) -> Result<(), BackupError> {
        if self.backend == target_backend && self.schema_hash == target_schema_hash {
            return Ok(());
        }
        if self.backend == target_backend
            && let Some(error) =
                canonical_key_storage_mismatch(&self.schema_hash, target_schema_hash)
        {
            return Err(error);
        }
        Err(BackupError::RestoreSchemaMismatch {
            backup_backend: self.backend.clone(),
            backup_schema_hash: schema_hash_for_diagnostic(&self.schema_hash),
            target_backend: target_backend.into(),
            target_schema_hash: schema_hash_for_diagnostic(target_schema_hash),
        })
    }

    pub(crate) async fn ensure_canonical_identity_unchanged(
        &self,
        database: &dyn GraphqlOrmBackupAdapter,
    ) -> Result<(), BackupError> {
        if self.schema_hash.starts_with(CANONICAL_KEY_SCHEMA_PREFIX) {
            let current = database.schema_snapshot().await?;
            if current.schema_hash != self.schema_hash {
                let detail =
                    canonical_key_storage_mismatch(&self.schema_hash, &current.schema_hash)
                        .map_or_else(String::new, |error| format!("{error}; "));
                return Err(BackupError::InvalidManifestChain {
                    reason: format!(
                        "{detail}canonical key storage or schema changed during export; start a new full backup"
                    ),
                });
            }
        }
        Ok(())
    }
}

/// Full export for one table.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BackupTableExport {
    /// Table name.
    pub table_name: String,
    /// Rows exported for this table.
    pub rows: Vec<BackupRow>,
}

/// Logical database row used in table and change payloads.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BackupRow {
    /// Table name.
    pub table_name: String,
    /// Stable primary-key string.
    pub primary_key: String,
    /// Adapter-provided row hash.
    pub row_hash: String,
    /// JSON-compatible row values.
    pub values: serde_json::Map<String, Value>,
}

/// Incremental change action.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum BackupChangeAction {
    /// New row.
    Create,
    /// Existing row updated.
    Update,
    /// Row deleted.
    Delete,
}

/// One incremental row change.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BackupChangeExport {
    /// Table name.
    pub table_name: String,
    /// Stable primary-key string.
    pub primary_key: String,
    /// Change action.
    pub action: BackupChangeAction,
    /// Row body for create/update changes.
    ///
    /// [`crate::compact_chain`] requires `Some(row)` for every `Create` and
    /// `Update` change and refuses `None` fail-closed with
    /// [`BackupError::MissingCompactionChangeRow`].
    pub row: Option<BackupRow>,
    /// Change time as UTC Unix seconds.
    pub changed_at: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_entity_set_changes_report_restore_schema_mismatch() {
        let base = format!(
            "{CANONICAL_KEY_SCHEMA_PREFIX}base:{}",
            r#"[["records","id",[23,-1]]]"#
        );
        let extended = format!(
            "{CANONICAL_KEY_SCHEMA_PREFIX}extended:{}",
            r#"[["extra","id",[23,-1]],["records","id",[20,-1]]]"#
        );

        for (backup, target) in [(&base, &extended), (&extended, &base)] {
            let schema = GraphqlOrmBackupSchema {
                backend: "postgres".into(),
                migration_version: "1".into(),
                schema_hash: backup.clone(),
            };
            let result = schema.ensure_restore_compatible("postgres", target);
            assert!(
                matches!(result, Err(BackupError::RestoreSchemaMismatch { .. })),
                "{result:?}"
            );
        }
    }
}
