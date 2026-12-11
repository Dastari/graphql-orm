use std::{
    collections::{BTreeMap, HashMap, HashSet},
    future::Future,
    pin::Pin,
};

use bytes::Bytes;
use futures_util::{StreamExt, stream};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use graphql_orm_storage::StorageByteStream;

use crate::{
    BACKUP_FORMAT_VERSION, BackupByteLimit, BackupCapacityLimitKind, BackupCapacityLimits,
    BackupChangeAction, BackupChangeExport, BackupError, BackupKind, BackupObjectIndex,
    BackupRepository, BackupSnapshotManifest, BackupTableExport, BackupTableExportSink,
    BackupTombstone, DatabaseBackupManifest, FullExportObjectCollector, GraphqlOrmBackupAdapter,
    GraphqlOrmBackupSchema, ObjectBackupEntry, RepositoryLock, RepositoryLockOptions,
    TableBackupEntry, authenticate_manifest,
    manifest::{
        load_manifest_chain_with_identity, required_authenticator, sha256_hex, validate_sha256_hex,
        validate_table_name,
    },
    payload::{check_backup_limit, encode_jsonl_entries},
};

/// Manifest format identifier for newline-delimited JSON database exports.
pub const DATABASE_EXPORT_FORMAT: &str = "jsonl";
/// Default number of concurrent object/payload operations.
pub const DEFAULT_OBJECT_CONCURRENCY: usize = 8;

/// Runtime tuning options for backup, incremental, and compaction operations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackupExecutionOptions {
    /// Maximum number of concurrent object writes/checks.
    pub object_concurrency: usize,
    /// Advisory repository lock settings.
    pub lock: RepositoryLockOptions,
    /// Cooperative cancellation signal, checked at safe points.
    pub cancellation: BackupCancellation,
}

impl Default for BackupExecutionOptions {
    fn default() -> Self {
        Self {
            object_concurrency: DEFAULT_OBJECT_CONCURRENCY,
            lock: RepositoryLockOptions::default(),
            cancellation: BackupCancellation::default(),
        }
    }
}

/// Cooperative cancellation for backup, incremental backup, compaction,
/// restore and verification.
///
/// Clones share one signal. After [`BackupCancellation::cancel`], a writer
/// stops at its next safe point: before a payload, object or manifest write,
/// never during one. Object uploads already in flight run to completion and
/// no new one starts. It then removes the snapshot payloads it wrote,
/// releases the repository lock and returns [`BackupError::Cancelled`]. Once
/// the manifest is written the snapshot is committed and cancellation no
/// longer applies. Restore stops before its next manifest, payload, apply call
/// or object, and verification before its next checksum read; both release
/// the lock. If releasing the lock fails, the operation instead returns
/// [`BackupError::LockNotReleased`] with the cancellation as its `operation`
/// and the run that still holds the lock.
///
/// Dropping the operation's future instead cannot release the lock, because
/// release is asynchronous. The lock then keeps its owner record; see
/// [`crate::break_repository_lock`].
#[derive(Clone, Debug, Default)]
pub struct BackupCancellation {
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl BackupCancellation {
    /// Creates a signal that is not cancelled.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Requests cancellation of every operation that uses this signal.
    pub fn cancel(&self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether cancellation was requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// A safe point: fails with [`BackupError::Cancelled`] once cancelled.
    pub(crate) fn check(&self) -> Result<(), BackupError> {
        if self.is_cancelled() {
            Err(BackupError::Cancelled)
        } else {
            Ok(())
        }
    }
}

impl PartialEq for BackupCancellation {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.cancelled, &other.cancelled)
    }
}

impl Eq for BackupCancellation {}

/// Extended configuration for [`create_full_backup_with_config`] and
/// [`create_incremental_backup_with_config`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct BackupSnapshotConfig {
    /// Execution, lock, and cancellation options.
    pub execution: BackupExecutionOptions,
    /// Opaque, namespaced key/value metadata recorded in the sealed manifest.
    pub metadata: BTreeMap<String, String>,
}

impl BackupSnapshotConfig {
    /// Creates default snapshot backup configuration.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets execution, lock, and cancellation options.
    #[must_use]
    pub fn with_execution_options(mut self, execution: BackupExecutionOptions) -> Self {
        self.execution = execution;
        self
    }

    /// Inserts one opaque, namespaced metadata entry to record in the manifest.
    #[must_use]
    pub fn with_metadata_entry(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.metadata.insert(key.into(), value.into());
        self
    }

    /// Replaces the metadata entries recorded in the manifest.
    #[must_use]
    pub fn with_metadata(mut self, metadata: BTreeMap<String, String>) -> Self {
        self.metadata = metadata;
        self
    }
}

/// Request metadata for a full backup.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FullBackupRequest {
    /// Snapshot id to write.
    pub snapshot_id: Uuid,
    /// Snapshot creation time as UTC Unix seconds.
    pub created_at: i64,
    /// Stable application identifier.
    pub app_id: String,
    /// Application version that produced the snapshot.
    pub app_version: String,
}

/// Result returned after writing a full backup.
#[derive(Clone, Debug, PartialEq)]
pub struct FullBackupResult {
    /// Manifest written for the full backup.
    pub manifest: BackupSnapshotManifest,
}

/// Request metadata for an incremental backup.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IncrementalBackupRequest {
    /// Snapshot id to write.
    pub snapshot_id: Uuid,
    /// Parent full, synthetic-full, or incremental snapshot id.
    pub parent_snapshot_id: Uuid,
    /// Snapshot creation time as UTC Unix seconds.
    pub created_at: i64,
    /// Stable application identifier.
    pub app_id: String,
    /// Application version that produced the snapshot.
    pub app_version: String,
}

/// Result returned after writing an incremental backup.
#[derive(Clone, Debug, PartialEq)]
pub struct IncrementalBackupResult {
    /// Manifest written for the incremental backup.
    pub manifest: BackupSnapshotManifest,
}

/// Returns the manifest key for a snapshot id.
#[must_use]
pub fn snapshot_manifest_key(snapshot_id: Uuid) -> String {
    format!("snapshots/{snapshot_id}/manifest.json")
}

/// Returns the zstd-compressed table export key used by the snapshot format.
#[must_use]
pub fn database_table_key(snapshot_id: Uuid, table_name: &str) -> String {
    format!("snapshots/{snapshot_id}/database/tables/{table_name}.jsonl.zst")
}

/// Returns the repository key for a table's zstd-compressed change journal.
#[must_use]
pub fn database_changes_key(snapshot_id: Uuid, table_name: &str) -> String {
    format!("snapshots/{snapshot_id}/database/changes/{table_name}.jsonl.zst")
}

/// Returns the content-addressed repository key for a lowercase SHA-256 digest.
#[must_use]
pub fn object_content_key(sha256_hex: &str) -> String {
    let shard_a = sha256_hex.get(0..2).unwrap_or("00");
    let shard_b = sha256_hex.get(2..4).unwrap_or("00");
    format!("objects/sha256/{shard_a}/{shard_b}/{sha256_hex}")
}

/// Creates a full snapshot in the repository.
///
/// Under the repository lock it refuses a snapshot id that already has a
/// manifest or payloads, and streams one table at a time from
/// [`GraphqlOrmBackupAdapter::export_full`], enforcing the repository handle's
/// [`crate::BackupCapacityLimits`] on each table and cumulatively across the
/// stage as payloads are encoded and written so the snapshot can be restored
/// with the same limits. A run that fails or is cancelled before its manifest
/// write removes the snapshot payloads it wrote; object blobs it added stay
/// content-addressed and unreferenced until [`crate::prune`].
///
/// # Errors
///
/// Returns [`BackupError::SnapshotExists`] for a used snapshot id,
/// [`BackupError::BackupCapacityExceeded`] for a payload over a limit,
/// [`BackupError::Cancelled`], [`BackupError::LockReleaseFailed`] if the
/// snapshot was committed but the lock was not released, or another
/// [`BackupError`] if planning fails, table serialization or compression
/// fails, object loading/checksum validation fails, or any repository write
/// fails.
pub async fn create_full_backup(
    repository: &dyn BackupRepository,
    database: &dyn GraphqlOrmBackupAdapter,
    objects: &dyn BackupObjectIndex,
    request: FullBackupRequest,
) -> Result<FullBackupResult, BackupError> {
    create_full_backup_with_options(
        repository,
        database,
        objects,
        request,
        &BackupExecutionOptions::default(),
    )
    .await
}

/// Creates a full snapshot with explicit execution options.
///
/// # Errors
///
/// Returns [`BackupError`] if planning fails, table serialization or
/// compression fails, object loading/checksum validation fails, locking fails,
/// or any repository write fails.
pub async fn create_full_backup_with_options(
    repository: &dyn BackupRepository,
    database: &dyn GraphqlOrmBackupAdapter,
    objects: &dyn BackupObjectIndex,
    request: FullBackupRequest,
    options: &BackupExecutionOptions,
) -> Result<FullBackupResult, BackupError> {
    let config = BackupSnapshotConfig::default().with_execution_options(options.clone());
    create_full_backup_with_config(repository, database, objects, request, &config).await
}

/// Creates a full snapshot with explicit execution options and optional
/// opaque, namespaced manifest metadata.
///
/// Metadata from [`GraphqlOrmBackupAdapter::backup_metadata`] and
/// [`BackupSnapshotConfig::metadata`] is merged and validated before acquiring
/// the repository lock or exporting rows. Conflicting values for the same key
/// or out-of-bounds entries fail with [`BackupError::InvalidManifestMetadata`].
///
/// # Errors
///
/// Returns [`BackupError::InvalidManifestMetadata`] if metadata validation
/// fails, or another [`BackupError`] if planning, encoding, locking, or
/// repository writes fail.
pub async fn create_full_backup_with_config(
    repository: &dyn BackupRepository,
    database: &dyn GraphqlOrmBackupAdapter,
    objects: &dyn BackupObjectIndex,
    request: FullBackupRequest,
    config: &BackupSnapshotConfig,
) -> Result<FullBackupResult, BackupError> {
    database.ensure_backup_restore_allowed()?;
    objects.ensure_backup_allowed()?;
    let metadata =
        crate::metadata::merge_backup_metadata(database.backup_metadata()?, &config.metadata)?;
    // Refuse before writing payloads that no sealed manifest would reference.
    required_authenticator(repository)?.require_repository_identity()?;
    let lock =
        RepositoryLock::acquire_for(repository, &config.execution.lock, "full_backup").await?;
    let snapshot_id = request.snapshot_id;
    let mut write = SnapshotWrite::default();
    let result = create_full_backup_inner(
        repository,
        database,
        objects,
        request,
        &config.execution,
        metadata,
        &mut write,
    )
    .await;
    let result = remove_failed_snapshot(repository, snapshot_id, &write, result).await;
    lock.finish(result, |result| Some(result.manifest.snapshot_id))
        .await
}

struct StreamingTableUploadSink<'a> {
    repository: &'a dyn BackupRepository,
    snapshot_id: Uuid,
    stage_name: String,
    limits: BackupCapacityLimits,
    cancellation: &'a BackupCancellation,
    object_collector: &'a mut dyn FullExportObjectCollector,
    exported_tables: HashSet<String>,
    table_entries: Vec<TableBackupEntry>,
    row_count: u64,
    stage_decoded: u64,
    failure_detail: Option<String>,
}

impl StreamingTableUploadSink<'_> {
    async fn write_table_inner(&mut self, table: BackupTableExport) -> Result<(), BackupError> {
        self.cancellation.check()?;
        ensure_table_name(self.snapshot_id, &table.table_name)?;
        if !self.exported_tables.insert(table.table_name.clone()) {
            return Err(BackupError::InvalidManifestEntry {
                snapshot_id: self.snapshot_id,
                reason: format!("table {} is exported more than once", table.table_name),
            });
        }
        self.object_collector.visit_table(&table).await?;
        let table_row_count = table.rows.len() as u64;
        let content_key = database_table_key(self.snapshot_id, &table.table_name);
        let encoded = encode_jsonl_entries(
            table.rows,
            content_key.clone(),
            self.stage_name.clone(),
            self.limits,
            self.stage_decoded,
        )
        .await?;
        self.cancellation.check()?;
        self.repository
            .put_blob(&content_key, encoded.bytes)
            .await?;
        self.stage_decoded = self.stage_decoded.saturating_add(encoded.decoded_bytes);
        self.row_count += table_row_count;
        self.table_entries.push(TableBackupEntry {
            table_name: table.table_name,
            row_count: table_row_count,
            content_key,
            sha256_hex: encoded.sha256_hex,
        });
        Ok(())
    }
}

impl BackupTableExportSink for StreamingTableUploadSink<'_> {
    fn write_table<'life0, 'async_trait>(
        &'life0 mut self,
        table: BackupTableExport,
    ) -> Pin<Box<dyn Future<Output = Result<(), BackupError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        if let Some(detail) = &self.failure_detail {
            let message = format!(
                "table export sink already failed and cannot accept further tables: {detail}"
            );
            return Box::pin(async move { Err(BackupError::Database { message }) });
        }
        // Pre-latch a cancellation sentinel before returning the future so
        // dropping the future (even before its first poll) or unwinding leaves
        // the sink poisoned. Only a completed `Ok(())` write clears it; an
        // `Err` replaces it with the underlying error detail.
        self.failure_detail = Some(format!(
            "table '{}' write future was cancelled or dropped before completion",
            table.table_name
        ));
        Box::pin(async move {
            let result = self.write_table_inner(table).await;
            match &result {
                Ok(()) => self.failure_detail = None,
                Err(err) => self.failure_detail = Some(err.to_string()),
            }
            result
        })
    }
}

async fn create_full_backup_inner(
    repository: &dyn BackupRepository,
    database: &dyn GraphqlOrmBackupAdapter,
    objects: &dyn BackupObjectIndex,
    request: FullBackupRequest,
    options: &BackupExecutionOptions,
    metadata: BTreeMap<String, String>,
    write: &mut SnapshotWrite,
) -> Result<FullBackupResult, BackupError> {
    // Under the lock, refuse a foreign durable identity before exports or payload writes.
    let verified_identity = crate::manifest::repository_identity(repository, true).await?;
    claim_snapshot_id(repository, request.snapshot_id, write).await?;
    options.cancellation.check()?;
    let limits = repository.capacity_limits();
    let schema = database.schema_snapshot().await?;
    let mut object_collector = objects.start_full_export_object_collection().await?;
    let stage_name = format!("snapshots/{}/database", request.snapshot_id);
    let mut sink = StreamingTableUploadSink {
        repository,
        snapshot_id: request.snapshot_id,
        stage_name,
        limits,
        cancellation: &options.cancellation,
        object_collector: object_collector.as_mut(),
        exported_tables: HashSet::new(),
        table_entries: Vec::new(),
        row_count: 0,
        stage_decoded: 0,
        failure_detail: None,
    };
    database.export_full(&mut sink).await?;
    let StreamingTableUploadSink {
        table_entries,
        row_count,
        failure_detail,
        ..
    } = sink;
    if let Some(detail) = failure_detail {
        return Err(BackupError::Database {
            message: format!("export_full returned Ok after table sink failed: {detail}"),
        });
    }

    schema.ensure_canonical_identity_unchanged(database).await?;
    let object_refs = object_collector.finish().await?;
    validate_object_refs(request.snapshot_id, &object_refs)?;
    check_declared_object_sizes(limits, &object_refs)?;

    let object_entries = write_object_entries(repository, objects, &object_refs, options).await?;
    options.cancellation.check()?;

    let mut manifest = BackupSnapshotManifest {
        format_version: BACKUP_FORMAT_VERSION,
        snapshot_id: request.snapshot_id,
        parent_snapshot_id: None,
        created_at: request.created_at,
        app_id: request.app_id,
        app_version: request.app_version,
        graphql_orm_schema_version: schema.migration_version,
        graphql_orm_schema_hash: schema.schema_hash,
        database_backend: schema.backend,
        backup_kind: BackupKind::Full,
        database: DatabaseBackupManifest {
            export_format: DATABASE_EXPORT_FORMAT.to_string(),
            compression: crate::BackupCompression::Zstd,
            row_count,
            table_count: table_entries.len() as u64,
            tables: table_entries,
            changes: Vec::new(),
        },
        objects: object_entries,
        tombstones: Vec::new(),
        metadata,
        checksum: String::new(),
        authentication: None,
    };

    write_manifest_tracked_with_identity(repository, &mut manifest, write, Some(verified_identity))
        .await?;

    Ok(FullBackupResult { manifest })
}

/// Creates an incremental snapshot in the repository.
///
/// Under the repository lock it refuses a snapshot id already in use and
/// loads and authenticates the parent's whole chain, refusing a parent that is
/// missing, invalid or recorded for another application, backend or schema,
/// all before exporting or writing anything. Payloads are checked against the
/// same limits as [`create_full_backup`], and a failed or cancelled run removes
/// the payloads it wrote.
///
/// # Errors
///
/// Returns [`BackupError`] if schema lookup, incremental export, object
/// discovery/loading, payload serialization/compression, checksum validation,
/// or repository writes fail.
pub async fn create_incremental_backup(
    repository: &dyn BackupRepository,
    database: &dyn GraphqlOrmBackupAdapter,
    objects: &dyn BackupObjectIndex,
    request: IncrementalBackupRequest,
) -> Result<IncrementalBackupResult, BackupError> {
    create_incremental_backup_with_options(
        repository,
        database,
        objects,
        request,
        &BackupExecutionOptions::default(),
    )
    .await
}

/// Creates an incremental snapshot with explicit execution options.
///
/// # Errors
///
/// Returns [`BackupError`] if schema lookup, incremental export, object
/// discovery/loading, payload serialization/compression, checksum validation,
/// locking, or repository writes fail.
pub async fn create_incremental_backup_with_options(
    repository: &dyn BackupRepository,
    database: &dyn GraphqlOrmBackupAdapter,
    objects: &dyn BackupObjectIndex,
    request: IncrementalBackupRequest,
    options: &BackupExecutionOptions,
) -> Result<IncrementalBackupResult, BackupError> {
    let config = BackupSnapshotConfig::default().with_execution_options(options.clone());
    create_incremental_backup_with_config(repository, database, objects, request, &config).await
}

/// Creates an incremental snapshot with explicit execution options and
/// optional opaque, namespaced manifest metadata.
///
/// The merged metadata must match the parent snapshot's metadata; otherwise
/// creation fails with [`BackupError::InvalidManifestChain`] before exporting
/// rows or writing payloads.
///
/// # Errors
///
/// Returns [`BackupError::InvalidManifestMetadata`] if metadata validation
/// fails, [`BackupError::InvalidManifestChain`] if metadata differs from the
/// parent chain, or another [`BackupError`] if export, encoding, locking, or
/// repository writes fail.
pub async fn create_incremental_backup_with_config(
    repository: &dyn BackupRepository,
    database: &dyn GraphqlOrmBackupAdapter,
    objects: &dyn BackupObjectIndex,
    request: IncrementalBackupRequest,
    config: &BackupSnapshotConfig,
) -> Result<IncrementalBackupResult, BackupError> {
    database.ensure_backup_restore_allowed()?;
    objects.ensure_backup_allowed()?;
    let metadata =
        crate::metadata::merge_backup_metadata(database.backup_metadata()?, &config.metadata)?;
    required_authenticator(repository)?.require_repository_identity()?;
    let lock =
        RepositoryLock::acquire_for(repository, &config.execution.lock, "incremental_backup")
            .await?;
    let snapshot_id = request.snapshot_id;
    let mut write = SnapshotWrite::default();
    let result = create_incremental_backup_inner(
        repository,
        database,
        objects,
        request,
        &config.execution,
        metadata,
        &mut write,
    )
    .await;
    let result = remove_failed_snapshot(repository, snapshot_id, &write, result).await;
    lock.finish(result, |result| Some(result.manifest.snapshot_id))
        .await
}

async fn create_incremental_backup_inner(
    repository: &dyn BackupRepository,
    database: &dyn GraphqlOrmBackupAdapter,
    objects: &dyn BackupObjectIndex,
    request: IncrementalBackupRequest,
    options: &BackupExecutionOptions,
    metadata: BTreeMap<String, String>,
    write: &mut SnapshotWrite,
) -> Result<IncrementalBackupResult, BackupError> {
    // Under the lock, refuse a foreign durable identity before exports or payload writes.
    let verified_identity = crate::manifest::repository_identity(repository, true).await?;
    claim_snapshot_id(repository, request.snapshot_id, write).await?;
    if request.parent_snapshot_id == request.snapshot_id {
        return Err(BackupError::InvalidManifestEntry {
            snapshot_id: request.snapshot_id,
            reason: "snapshot is its own parent".to_string(),
        });
    }
    options.cancellation.check()?;
    let limits = repository.capacity_limits();
    // Restore rejects a chain whose members disagree, so refuse to extend a
    // parent the new snapshot could not be restored on top of.
    let mut cached_identity = Some(verified_identity);
    let parent_chain = load_manifest_chain_with_identity(
        repository,
        request.parent_snapshot_id,
        &mut cached_identity,
    )
    .await?;
    let schema = database.schema_snapshot().await?;
    ensure_extends_parent(&parent_chain, &request, &schema, &metadata)?;
    let changes = database
        .export_incremental(request.parent_snapshot_id)
        .await?;
    schema.ensure_canonical_identity_unchanged(database).await?;
    let object_refs = objects
        .objects_from_incremental_export(request.parent_snapshot_id, &changes)
        .await?;

    for change in &changes {
        ensure_table_name(request.snapshot_id, &change.table_name)?;
    }
    validate_object_refs(request.snapshot_id, &object_refs)?;
    check_declared_object_sizes(limits, &object_refs)?;

    let mut change_count = 0_u64;
    let tombstones = changes_to_tombstones(&changes);
    let groups = group_changes_by_table(changes);
    let stage_name = format!("snapshots/{}/database", request.snapshot_id);
    let mut encoded_changes = Vec::with_capacity(groups.len());
    let mut stage_decoded = 0_u64;
    for group in groups {
        options.cancellation.check()?;
        let table_change_count = group.changes.len() as u64;
        let content_key = database_changes_key(request.snapshot_id, &group.table_name);
        let encoded = encode_jsonl_entries(
            group.changes,
            content_key.clone(),
            stage_name.clone(),
            limits,
            stage_decoded,
        )
        .await?;
        stage_decoded = stage_decoded.saturating_add(encoded.decoded_bytes);
        change_count += table_change_count;
        encoded_changes.push((
            TableBackupEntry {
                table_name: group.table_name,
                row_count: table_change_count,
                content_key,
                sha256_hex: encoded.sha256_hex,
            },
            encoded.bytes,
        ));
    }
    let mut change_entries = Vec::with_capacity(encoded_changes.len());
    for (entry, bytes) in encoded_changes {
        options.cancellation.check()?;
        repository.put_blob(&entry.content_key, bytes).await?;
        change_entries.push(entry);
    }

    let object_entries = write_object_entries(repository, objects, &object_refs, options).await?;
    options.cancellation.check()?;

    let mut manifest = BackupSnapshotManifest {
        format_version: BACKUP_FORMAT_VERSION,
        snapshot_id: request.snapshot_id,
        parent_snapshot_id: Some(request.parent_snapshot_id),
        created_at: request.created_at,
        app_id: request.app_id,
        app_version: request.app_version,
        graphql_orm_schema_version: schema.migration_version,
        graphql_orm_schema_hash: schema.schema_hash,
        database_backend: schema.backend,
        backup_kind: BackupKind::Incremental,
        database: DatabaseBackupManifest {
            export_format: DATABASE_EXPORT_FORMAT.to_string(),
            compression: crate::BackupCompression::Zstd,
            row_count: change_count,
            table_count: 0,
            tables: Vec::new(),
            changes: change_entries,
        },
        objects: object_entries,
        tombstones,
        metadata,
        checksum: String::new(),
        authentication: None,
    };

    write_manifest_tracked_with_identity(repository, &mut manifest, write, Some(verified_identity))
        .await?;

    Ok(IncrementalBackupResult { manifest })
}

/// Seals a manifest with the repository's host key and writes it as the final
/// snapshot blob.
///
/// This is a low-level building block: it takes no repository lock, so the
/// caller must coordinate with other operations. It never overwrites: the
/// manifest is created with an atomic conditional write and an existing
/// snapshot id fails with [`BackupError::SnapshotExists`]. A sealed manifest
/// is immutable; write a new snapshot instead of rewriting one.
///
/// # Errors
///
/// Returns [`BackupError::SnapshotExists`] if the snapshot already has a
/// manifest, [`BackupError::ManifestAuthenticationRequired`] if the repository
/// has no authenticator, [`BackupError::UnsupportedManifestFormat`] unless the
/// manifest uses [`crate::BACKUP_FORMAT_VERSION`],
/// [`BackupError::InvalidManifestEntry`] for an entry outside its namespace,
/// [`BackupError::BackupCapacityExceeded`] if the manifest is larger than
/// [`crate::BackupCapacityLimits::buffered_bytes`], which manifest loading
/// enforces, or another [`BackupError`] if the manifest cannot be serialized or
/// written.
pub async fn write_manifest(
    repository: &dyn BackupRepository,
    manifest: &mut BackupSnapshotManifest,
) -> Result<(), BackupError> {
    write_manifest_tracked_with_identity(repository, manifest, &mut SnapshotWrite::default(), None)
        .await
}

pub(crate) async fn write_manifest_tracked_with_identity(
    repository: &dyn BackupRepository,
    manifest: &mut BackupSnapshotManifest,
    write: &mut SnapshotWrite,
    verified_identity: Option<Uuid>,
) -> Result<(), BackupError> {
    required_authenticator(repository)?.require_repository_identity()?;
    if verified_identity.is_none() {
        crate::manifest::repository_identity(repository, true).await?;
    }
    authenticate_manifest(required_authenticator(repository)?, manifest)?;
    let body = serde_json::to_vec_pretty(manifest)?;
    let key = snapshot_manifest_key(manifest.snapshot_id);
    check_backup_limit(
        repository.capacity_limits().buffered_bytes,
        u64::try_from(body.len()).unwrap_or(u64::MAX),
        &key,
        BackupCapacityLimitKind::StoredPayload,
    )?;
    // From here the manifest may reach storage even if the write reports an
    // error, so a failed run must not remove the payloads it would reference.
    write.manifest_attempted = true;
    if repository
        .put_blob_if_absent(&key, Bytes::from(body))
        .await?
    {
        Ok(())
    } else {
        Err(BackupError::SnapshotExists {
            snapshot_id: manifest.snapshot_id,
        })
    }
}

/// What a snapshot writer has done, so a failed run removes only its own
/// payloads.
#[derive(Default)]
pub(crate) struct SnapshotWrite {
    /// The id was verified unused under the lock: payloads below it are ours.
    pub(crate) claimed: bool,
    /// The manifest write was attempted, so the outcome may be committed.
    pub(crate) manifest_attempted: bool,
}

fn snapshot_prefix(snapshot_id: Uuid) -> String {
    format!("snapshots/{snapshot_id}/")
}

/// Every stored blob below a snapshot's directory, including its manifest.
pub(crate) async fn snapshot_blob_keys(
    repository: &dyn BackupRepository,
    snapshot_id: Uuid,
) -> Result<Vec<String>, BackupError> {
    let prefix = snapshot_prefix(snapshot_id);
    let mut keys = repository
        .list_blobs(&format!("snapshots/{snapshot_id}"))
        .await?;
    keys.retain(|key| key.starts_with(&prefix));
    Ok(keys)
}

/// Refuses a snapshot id that has a manifest or any payload, before any write.
pub(crate) async fn claim_snapshot_id(
    repository: &dyn BackupRepository,
    snapshot_id: Uuid,
    write: &mut SnapshotWrite,
) -> Result<(), BackupError> {
    if repository
        .blob_exists(&snapshot_manifest_key(snapshot_id))
        .await?
        || !snapshot_blob_keys(repository, snapshot_id)
            .await?
            .is_empty()
    {
        return Err(BackupError::SnapshotExists { snapshot_id });
    }
    write.claimed = true;
    Ok(())
}

/// Removes the payloads a failed run wrote below its claimed snapshot id.
///
/// Nothing is removed once the manifest write was attempted: its outcome is
/// unknown, and if it landed the payloads belong to a committed snapshot.
/// Removal is best effort; [`crate::prune`] removes whatever remains.
pub(crate) async fn remove_failed_snapshot<T>(
    repository: &dyn BackupRepository,
    snapshot_id: Uuid,
    write: &SnapshotWrite,
    result: Result<T, BackupError>,
) -> Result<T, BackupError> {
    if result.is_err()
        && write.claimed
        && !write.manifest_attempted
        && let Ok(keys) = snapshot_blob_keys(repository, snapshot_id).await
    {
        for key in keys {
            let _ = repository.delete_blob(&key).await;
        }
    }
    result
}

/// Refuses an incremental whose parent chain restore would not accept it on.
fn ensure_extends_parent(
    parent_chain: &[BackupSnapshotManifest],
    request: &IncrementalBackupRequest,
    schema: &GraphqlOrmBackupSchema,
    metadata: &BTreeMap<String, String>,
) -> Result<(), BackupError> {
    let parent = parent_chain
        .last()
        .ok_or_else(|| BackupError::InvalidManifestChain {
            reason: "manifest chain is empty".to_string(),
        })?;
    let mismatch = if parent.app_id != request.app_id {
        Some("app_id")
    } else if parent.database_backend != schema.backend {
        Some("database backend")
    } else if parent.graphql_orm_schema_hash != schema.schema_hash {
        let detail = crate::database::canonical_key_storage_mismatch(
            &parent.graphql_orm_schema_hash,
            &schema.schema_hash,
        )
        .map_or_else(String::new, |error| format!("{error}; "));
        return Err(BackupError::InvalidManifestChain {
            reason: format!(
                "{detail}incremental snapshot {} schema hash does not match parent {}; start a new full backup after a schema or change journal key encoding change",
                request.snapshot_id, parent.snapshot_id
            ),
        });
    } else if &parent.metadata != metadata {
        return Err(BackupError::InvalidManifestChain {
            reason: format!(
                "incremental snapshot {} metadata does not match parent {}; start a new full backup after a metadata change",
                request.snapshot_id, parent.snapshot_id
            ),
        });
    } else {
        None
    };
    match mismatch {
        Some(field) => Err(BackupError::InvalidManifestChain {
            reason: format!(
                "incremental snapshot {} {field} does not match parent {}",
                request.snapshot_id, parent.snapshot_id
            ),
        }),
        None => Ok(()),
    }
}

/// Refuses objects whose declared size is over the object limit, before any
/// write. Streamed sizes are checked again while writing.
fn check_declared_object_sizes(
    limits: BackupCapacityLimits,
    object_refs: &[crate::BackupObjectRef],
) -> Result<(), BackupError> {
    for object in object_refs {
        check_backup_limit(
            limits.object_bytes,
            object.size_bytes,
            &object.storage_key,
            BackupCapacityLimitKind::Object,
        )?;
    }
    Ok(())
}

/// Computes the lowercase hexadecimal SHA-256 digest of the supplied bytes.
#[must_use]
pub fn bytes_sha256_hex(bytes: &[u8]) -> String {
    sha256_hex(bytes)
}

fn ensure_table_name(snapshot_id: Uuid, table_name: &str) -> Result<(), BackupError> {
    validate_table_name(table_name).map_err(|reason| BackupError::InvalidManifestEntry {
        snapshot_id,
        reason,
    })
}

/// Refuses object references that restore could not accept, before object writes or manifest commit.
fn validate_object_refs(
    snapshot_id: Uuid,
    object_refs: &[crate::BackupObjectRef],
) -> Result<(), BackupError> {
    for object in object_refs {
        validate_sha256_hex(&object.sha256_hex).map_err(|reason| {
            BackupError::InvalidManifestEntry {
                snapshot_id,
                reason,
            }
        })?;
        crate::restore::validate_storage_key(&object.storage_key)?;
    }
    Ok(())
}

struct ObjectContentGroup {
    content_key: String,
    members: Vec<(usize, crate::BackupObjectRef)>,
}

/// Groups object references by `content_key` in first-seen order so each unique
/// content-addressed repository blob is checked, uploaded, or verified at most
/// once per backup.
fn group_objects_by_content_key(object_refs: &[crate::BackupObjectRef]) -> Vec<ObjectContentGroup> {
    let mut groups = Vec::<ObjectContentGroup>::new();
    let mut index_by_key = HashMap::<String, usize>::new();
    for (index, object) in object_refs.iter().cloned().enumerate() {
        let content_key = object_content_key(&object.sha256_hex);
        match index_by_key.get(&content_key) {
            Some(&position) => groups[position].members.push((index, object)),
            None => {
                index_by_key.insert(content_key.clone(), groups.len());
                groups.push(ObjectContentGroup {
                    content_key,
                    members: vec![(index, object)],
                });
            }
        }
    }
    groups
}

async fn write_object_entries(
    repository: &dyn BackupRepository,
    objects: &dyn BackupObjectIndex,
    object_refs: &[crate::BackupObjectRef],
    options: &BackupExecutionOptions,
) -> Result<Vec<ObjectBackupEntry>, BackupError> {
    let concurrency = options.object_concurrency.max(1);
    let limit = repository.capacity_limits().object_bytes;
    let groups = group_objects_by_content_key(object_refs);
    let cancellation = options.cancellation.clone();
    // Set by the first failure. Uploads already in flight are awaited rather
    // than dropped mid-request, so none can land after the lock is released.
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let outcomes = stream::iter(groups)
        .map(|group| {
            let cancellation = cancellation.clone();
            let stop = std::sync::Arc::clone(&stop);
            async move {
                // A safe point: a group that has not started is never begun.
                if cancellation.is_cancelled() || stop.load(std::sync::atomic::Ordering::SeqCst) {
                    return None;
                }
                let outcome = write_object_content_group(
                    repository,
                    objects,
                    group,
                    limit,
                    &cancellation,
                    &stop,
                )
                .await;
                if matches!(outcome, Some(Err(_))) {
                    stop.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                outcome
            }
        })
        .buffer_unordered(concurrency)
        .collect::<Vec<_>>()
        .await;
    let mut object_entries = Vec::with_capacity(object_refs.len());
    let mut skipped = false;
    for outcome in outcomes {
        match outcome {
            Some(Ok(group_entries)) => object_entries.extend(group_entries),
            Some(Err(error)) => return Err(error),
            None => skipped = true,
        }
    }
    if skipped {
        return Err(BackupError::Cancelled);
    }
    object_entries.sort_by_key(|(index, _)| *index);
    let object_entries = object_entries.into_iter().map(|(_, entry)| entry).collect();
    Ok(object_entries)
}

/// Streamed hash, byte count, limit-hit flag, and EOF marker.
#[derive(Clone)]
struct ObjectStreamState {
    hasher: Sha256,
    streamed: u64,
    limit_hit: bool,
    eof: bool,
}

async fn write_object_content_group(
    repository: &dyn BackupRepository,
    objects: &dyn BackupObjectIndex,
    group: ObjectContentGroup,
    limit: BackupByteLimit,
    cancellation: &BackupCancellation,
    stop: &std::sync::atomic::AtomicBool,
) -> Option<Result<Vec<(usize, ObjectBackupEntry)>, BackupError>> {
    let mut members = group.members.into_iter();
    let (primary_index, primary) = members.next()?;
    let content_key = group.content_key;

    let observed_size =
        match ensure_content_blob(repository, objects, &content_key, &primary, limit).await {
            Ok(size) => size,
            Err(error) => return Some(Err(error)),
        };

    let mut entries = Vec::with_capacity(1 + members.len());
    let mut verified_storage_keys = HashSet::new();
    verified_storage_keys.insert(primary.storage_key.clone());
    entries.push((
        primary_index,
        ObjectBackupEntry {
            object_id: primary.object_id,
            storage_key: primary.storage_key,
            content_key: content_key.clone(),
            sha256_hex: primary.sha256_hex,
            size_bytes: observed_size,
            mime_type: primary.mime_type,
        },
    ));

    for (index, duplicate) in members {
        if cancellation.is_cancelled() || stop.load(std::sync::atomic::Ordering::SeqCst) {
            return None;
        }
        // Each distinct live storage key must still be verified against its
        // recorded digest, without re-uploading or re-verifying the already
        // verified repository blob.
        if verified_storage_keys.insert(duplicate.storage_key.clone()) {
            let source = match objects.load_object_stream(&duplicate).await {
                Ok(source) => source,
                Err(error) => return Some(Err(error)),
            };
            let (source_checksum, source_size) =
                match hash_object_source(source, limit, &duplicate.storage_key).await {
                    Ok(result) => result,
                    Err(error) => return Some(Err(error)),
                };
            if source_checksum != duplicate.sha256_hex {
                return Some(Err(BackupError::ChecksumMismatch {
                    key: content_key,
                    expected: duplicate.sha256_hex,
                    actual: source_checksum,
                }));
            }
            if let Err(error) = check_backup_limit(
                limit,
                source_size,
                &duplicate.storage_key,
                BackupCapacityLimitKind::Object,
            ) {
                return Some(Err(error));
            }
        }
        entries.push((
            index,
            ObjectBackupEntry {
                object_id: duplicate.object_id,
                storage_key: duplicate.storage_key,
                content_key: content_key.clone(),
                sha256_hex: duplicate.sha256_hex,
                size_bytes: observed_size,
                mime_type: duplicate.mime_type,
            },
        ));
    }

    Some(Ok(entries))
}

async fn ensure_content_blob(
    repository: &dyn BackupRepository,
    objects: &dyn BackupObjectIndex,
    content_key: &str,
    object: &crate::BackupObjectRef,
    limit: BackupByteLimit,
) -> Result<u64, BackupError> {
    // Check existence before uploading so already-deduplicated blobs never
    // stream an entire wasted upload only to be discarded on publish.
    if repository.blob_exists(content_key).await? {
        return verify_deduplicated_content(repository, objects, content_key, object, limit, None)
            .await;
    }

    let source = objects.load_object_stream(object).await?;
    if let Some(hint) = source.size_hint() {
        check_backup_limit(
            limit,
            hint,
            &object.storage_key,
            BackupCapacityLimitKind::Object,
        )?;
    }
    let initial = ObjectStreamState {
        hasher: Sha256::new(),
        streamed: 0,
        limit_hit: false,
        eof: false,
    };
    let hash_state = std::sync::Arc::new(std::sync::Mutex::new(initial));
    let stream_state = std::sync::Arc::clone(&hash_state);
    let stream = stream::unfold(Some(source.into_inner()), move |state| {
        let stream_state = std::sync::Arc::clone(&stream_state);
        async move {
            let mut inner = state?;
            match inner.next().await {
                Some(Ok(chunk)) => {
                    let mut guard = match stream_state.lock() {
                        Ok(guard) => guard,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    let Some(next) = guard.streamed.checked_add(chunk.len() as u64) else {
                        return Some((
                            Err(graphql_orm_storage::StorageError::PreconditionFailed {
                                key: "object stream".to_string(),
                                condition: "byte count overflow".to_string(),
                            }),
                            None,
                        ));
                    };
                    guard.streamed = next;
                    if let BackupByteLimit::Bytes(limit_bytes) = limit
                        && guard.streamed > limit_bytes
                    {
                        // Failing the body before its end aborts the conditional create.
                        guard.limit_hit = true;
                        return Some((
                            Err(graphql_orm_storage::StorageError::PreconditionFailed {
                                key: "object stream".to_string(),
                                condition: "object exceeds the configured object limit".to_string(),
                            }),
                            None,
                        ));
                    }
                    guard.hasher.update(&chunk);
                    Some((Ok(chunk), Some(inner)))
                }
                Some(Err(error)) => Some((Err(error), None)),
                None => {
                    let mut guard = match stream_state.lock() {
                        Ok(guard) => guard,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    guard.eof = true;
                    None
                }
            }
        }
    });
    let written = repository
        .put_blob_stream_if_absent(content_key, StorageByteStream::new(Box::pin(stream)))
        .await;
    let snapshot = match hash_state.lock() {
        Ok(state) => state.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    };
    if snapshot.limit_hit {
        if matches!(written, Ok(true)) {
            repository.delete_blob(content_key).await?;
        }
        check_backup_limit(
            limit,
            snapshot.streamed,
            &object.storage_key,
            BackupCapacityLimitKind::Object,
        )?;
    }
    let written = written?;
    if written {
        let actual = format!("{:x}", snapshot.hasher.finalize());
        if actual != object.sha256_hex {
            repository.delete_blob(content_key).await?;
            return Err(BackupError::ChecksumMismatch {
                key: content_key.to_string(),
                expected: object.sha256_hex.clone(),
                actual,
            });
        }
        Ok(snapshot.streamed)
    } else {
        // Rare race where the blob appeared between `blob_exists` and
        // `put_blob_stream_if_absent`. Reuse the already-computed source hash
        // when the upload stream reached EOF instead of re-reading the source.
        let computed = snapshot.eof.then(|| {
            (
                format!("{:x}", snapshot.hasher.finalize()),
                snapshot.streamed,
            )
        });
        verify_deduplicated_content(repository, objects, content_key, object, limit, computed).await
    }
}

async fn verify_deduplicated_content(
    repository: &dyn BackupRepository,
    objects: &dyn BackupObjectIndex,
    content_key: &str,
    object: &crate::BackupObjectRef,
    limit: BackupByteLimit,
    already_hashed: Option<(String, u64)>,
) -> Result<u64, BackupError> {
    // A matching stored blob does not establish that current source bytes still
    // match the index checksum. Preserve independent source validation before
    // reusing verified repository content.
    let (source_checksum, source_size) = match already_hashed {
        Some(result) => result,
        None => {
            hash_object_source(
                objects.load_object_stream(object).await?,
                limit,
                &object.storage_key,
            )
            .await?
        }
    };
    if source_checksum != object.sha256_hex {
        return Err(BackupError::ChecksumMismatch {
            key: content_key.to_string(),
            expected: object.sha256_hex.clone(),
            actual: source_checksum,
        });
    }
    check_backup_limit(
        limit,
        source_size,
        &object.storage_key,
        BackupCapacityLimitKind::Object,
    )?;
    // Bound the existing repository comparison read by the confirmed source size.
    crate::verify::verify_blob_checksum(
        repository,
        content_key.to_string(),
        object.sha256_hex.clone(),
        BackupByteLimit::Bytes(source_size),
    )
    .await
}

pub(crate) async fn hash_object_source(
    source: StorageByteStream,
    limit: BackupByteLimit,
    storage_key: &str,
) -> Result<(String, u64), BackupError> {
    if let Some(hint) = source.size_hint() {
        check_backup_limit(limit, hint, storage_key, BackupCapacityLimitKind::Object)?;
    }
    let mut hasher = Sha256::new();
    let mut size = 0_u64;
    let mut stream = source.into_inner();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        size = size
            .checked_add(chunk.len() as u64)
            .ok_or(BackupError::CapacityExceeded {
                limit_bytes: u64::MAX,
            })?;
        check_backup_limit(limit, size, storage_key, BackupCapacityLimitKind::Object)?;
        hasher.update(&chunk);
    }
    Ok((format!("{:x}", hasher.finalize()), size))
}

struct ChangeGroup {
    table_name: String,
    changes: Vec<BackupChangeExport>,
}

/// Groups changes by table in one pass, keeping the tables in the order they
/// first appear and each table's changes in their original order.
fn group_changes_by_table(changes: Vec<BackupChangeExport>) -> Vec<ChangeGroup> {
    let mut groups = Vec::<ChangeGroup>::new();
    let mut index = HashMap::<String, usize>::new();
    for change in changes {
        match index.get(&change.table_name) {
            Some(&position) => groups[position].changes.push(change),
            None => {
                index.insert(change.table_name.clone(), groups.len());
                groups.push(ChangeGroup {
                    table_name: change.table_name.clone(),
                    changes: vec![change],
                });
            }
        }
    }
    groups
}

fn changes_to_tombstones(changes: &[BackupChangeExport]) -> Vec<BackupTombstone> {
    changes
        .iter()
        .filter(|change| matches!(change.action, BackupChangeAction::Delete))
        .map(|change| BackupTombstone {
            table_name: Some(change.table_name.clone()),
            primary_key: Some(change.primary_key.clone()),
            object_id: None,
            deleted_at: change.changed_at,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(table_name: &str, primary_key: &str) -> BackupChangeExport {
        BackupChangeExport {
            table_name: table_name.to_string(),
            primary_key: primary_key.to_string(),
            action: BackupChangeAction::Delete,
            row: None,
            changed_at: 0,
        }
    }

    /// Changes are grouped in one pass, keeping the tables in first-seen
    /// order and each table's changes in their original order (#540).
    #[test]
    fn changes_are_grouped_by_table_in_first_seen_order() {
        let groups = group_changes_by_table(vec![
            change("b", "1"),
            change("a", "1"),
            change("b", "2"),
            change("c", "1"),
            change("a", "2"),
        ]);
        let grouped: Vec<(String, Vec<String>)> = groups
            .into_iter()
            .map(|group| {
                (
                    group.table_name,
                    group
                        .changes
                        .into_iter()
                        .map(|change| change.primary_key)
                        .collect(),
                )
            })
            .collect();
        assert_eq!(
            grouped,
            vec![
                ("b".to_string(), vec!["1".to_string(), "2".to_string()]),
                ("a".to_string(), vec!["1".to_string(), "2".to_string()]),
                ("c".to_string(), vec!["1".to_string()]),
            ]
        );
    }
}
