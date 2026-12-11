use std::{
    collections::BTreeMap,
    fmt,
    pin::Pin,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
};

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::{Stream, StreamExt, TryStreamExt, stream};
use graphql_orm_storage::{
    BlobPutOptions, BlobStore, StorageByteStream, StorageError, validate_blob_key,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    BackupByteLimit, BackupChangeExport, BackupError, BackupObjectRef, BackupRepository,
    BackupSnapshotManifest, BackupTableExport, BackupTableExportSource, DEFAULT_OBJECT_CONCURRENCY,
    GraphqlOrmBackupAdapter, ObjectBackupEntry, RepositoryLock, RepositoryLockOptions,
    TableBackupEntry, collect_backup_stream, load_manifest_chain, manifest::required_authenticator,
    payload::load_jsonl_entries, verify_manifest_authenticity,
};

#[derive(Clone, Debug, Eq, PartialEq)]
/// Restore execution mode.
pub enum RestoreMode {
    /// Apply restore only if the target is empty.
    EmptyDatabase,
    /// Validate and parse without applying database changes.
    DryRun,
}

#[derive(Clone, Debug, Eq, PartialEq)]
/// Restore behavior flags passed to database adapters.
pub struct RestoreContext {
    /// Restore mode.
    pub mode: RestoreMode,
    /// Whether application policies should be disabled during restore.
    pub disable_policies: bool,
    /// Whether change journaling should be disabled during restore.
    pub disable_change_journal: bool,
}

/// Phase in which a database snapshot-chain restore failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RestoreFailurePhase {
    /// Chain, integrity, schema or target validation failed before apply calls.
    Validation,
    /// Downloading, decompressing or parsing a stage failed without applying it.
    Preparation,
    /// An adapter apply call failed and may have partially changed its target.
    Apply,
}

/// Progress reported when a database snapshot-chain restore fails.
///
/// Completed stages are calls that the adapter reported as successful. They are
/// not a safe resume checkpoint: the failing apply stage may be partially applied,
/// and orchestration does not roll back earlier stages.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RestoreFailureProgress {
    /// Snapshot requested by the caller.
    pub requested_snapshot_id: Uuid,
    /// Manifest being processed, when it was available at the failure boundary.
    pub failed_manifest_id: Option<Uuid>,
    /// Failure boundary; only apply can modify the failing stage's target.
    pub phase: RestoreFailurePhase,
    /// Manifests whose apply calls returned success, in execution order.
    /// This remains empty during dry run.
    pub completed_manifest_ids: Vec<Uuid>,
}

impl RestoreFailureProgress {
    /// Whether this restore attempt may have changed the target.
    ///
    /// Preparation never applies its failing stage, but prior completed stages
    /// may remain. An apply failure has an unknown outcome even with no completed
    /// stages. This says nothing about data that existed before the attempt.
    #[must_use]
    pub fn target_may_have_changed(&self) -> bool {
        self.phase == RestoreFailurePhase::Apply || !self.completed_manifest_ids.is_empty()
    }
}

impl fmt::Display for RestoreFailureProgress {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.phase {
            RestoreFailurePhase::Validation => {
                formatter.write_str("restore validation failed before any writes were attempted")
            }
            RestoreFailurePhase::Preparation if self.completed_manifest_ids.is_empty() => {
                formatter.write_str("restore preparation failed before any writes were attempted")
            }
            RestoreFailurePhase::Preparation => write!(
                formatter,
                "restore preparation failed after {} completed stages; target may contain earlier restored stages",
                self.completed_manifest_ids.len()
            ),
            RestoreFailurePhase::Apply => write!(
                formatter,
                "restore apply failed after {} completed stages; failing stage may be partially applied",
                self.completed_manifest_ids.len()
            ),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
/// Summary returned by `restore_snapshot`.
pub struct RestoreResult {
    /// Number of manifests in the restored chain.
    pub manifest_chain_len: usize,
    /// Number of full table payloads parsed.
    pub full_table_count: u64,
    /// Number of full rows parsed.
    pub full_row_count: u64,
    /// Number of incremental changes parsed.
    pub incremental_change_count: u64,
}

#[async_trait]
/// Sink used by `restore_objects` to rehydrate application object stores.
///
/// # Concurrency and buffering
///
/// [`restore_objects`] invokes [`restore_object_stream`](Self::restore_object_stream)
/// concurrently across up to [`DEFAULT_OBJECT_CONCURRENCY`] (8) objects at a
/// time by default, bounded by [`max_concurrency`](Self::max_concurrency) and
/// [`RestoreObjectsConfig::object_concurrency`].
///
/// Non-reentrant sinks, or sinks relying on the buffered default of
/// [`restore_object_stream`](Self::restore_object_stream) that want to bound
/// peak memory to one [`buffered_byte_limit`](Self::buffered_byte_limit) body
/// (rather than `concurrency × buffered_byte_limit()`), should override
/// [`max_concurrency`](Self::max_concurrency) to return `1` or pass
/// [`RestoreObjectsConfig::with_object_concurrency`] set to `1`.
pub trait RestoreObjectSink: Send + Sync {
    /// Limit used by the buffered default, independently for each object.
    fn buffered_byte_limit(&self) -> BackupByteLimit {
        BackupByteLimit::default()
    }

    /// Maximum number of concurrent [`restore_object_stream`](Self::restore_object_stream)
    /// calls this sink accepts.
    ///
    /// Defaults to [`DEFAULT_OBJECT_CONCURRENCY`] (8). Override to `1` for
    /// non-reentrant or strictly sequential sinks. Values below `1` are
    /// normalized to `1`.
    fn max_concurrency(&self) -> usize {
        DEFAULT_OBJECT_CONCURRENCY
    }

    /// Checks whether this sink may write an object, before any object is
    /// restored.
    ///
    /// [`restore_objects`] calls it for every object in the manifest first, so
    /// a rejected target fails the restore before the sink receives any
    /// bytes. Keys have already passed `graphql-orm-storage` key validation.
    /// The default accepts every such key; sinks that write to a shared store
    /// should restrict keys to the namespaces the restore owns.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError::RestoreTargetRejected`] or another
    /// [`BackupError`] to refuse the restore.
    fn check_restore_target(&self, _object: &BackupObjectRef) -> Result<(), BackupError> {
        Ok(())
    }

    /// Restores one object loaded from a backup repository.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError`] if the caller-supplied sink cannot persist the
    /// object bytes.
    async fn restore_object(
        &self,
        object: BackupObjectRef,
        bytes: Bytes,
    ) -> Result<(), BackupError>;

    /// Restores one object from a stream.
    ///
    /// Existing sinks remain compatible through the buffered default. Native
    /// streaming sinks should override this method.
    async fn restore_object_stream(
        &self,
        object: BackupObjectRef,
        body: StorageByteStream,
    ) -> Result<(), BackupError> {
        self.restore_object(
            object,
            collect_backup_stream(body, self.buffered_byte_limit()).await?,
        )
        .await
    }
}

/// Live-store keys that a [`BlobStoreRestoreObjectSink`] may write.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RestoreKeyScope {
    prefixes: Option<Vec<String>>,
}

impl RestoreKeyScope {
    /// Permits keys below any of the given prefixes, such as `media` for
    /// `media/...`. A prefix matches whole key segments only.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError::InvalidRepositoryKey`] if a prefix is not a valid
    /// blob key, or [`BackupError::RestoreTargetRejected`] if no prefix is
    /// given.
    pub fn prefixes<I, S>(prefixes: I) -> Result<Self, BackupError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let prefixes = prefixes
            .into_iter()
            .map(|prefix| {
                let prefix = prefix.into();
                validate_blob_key(&prefix)?;
                Ok(prefix)
            })
            .collect::<Result<Vec<_>, BackupError>>()?;
        if prefixes.is_empty() {
            return Err(BackupError::RestoreTargetRejected {
                storage_key: String::new(),
                reason: "a restore key scope needs at least one prefix".to_string(),
            });
        }
        Ok(Self {
            prefixes: Some(prefixes),
        })
    }

    /// Permits any valid key in the store. Use this only for a store, or a
    /// store prefix, that holds nothing but restored objects.
    #[must_use]
    pub fn entire_store() -> Self {
        Self { prefixes: None }
    }

    /// Whether this scope permits a key.
    #[must_use]
    pub fn permits(&self, key: &str) -> bool {
        validate_blob_key(key).is_ok()
            && self.prefixes.as_ref().is_none_or(|prefixes| {
                prefixes.iter().any(|prefix| {
                    key.strip_prefix(prefix.as_str())
                        .is_some_and(|rest| rest.starts_with('/'))
                })
            })
    }
}

/// [`RestoreObjectSink`] that writes object bytes back to a
/// `graphql-orm-storage` [`BlobStore`] at each object's original storage key.
///
/// It writes only keys inside its [`RestoreKeyScope`] and never overwrites:
/// each object is created with [`BlobStore::put_blob_if_not_exists`]. A key
/// that already holds the same bytes is left in place, which keeps a repeated
/// restore idempotent; a key that holds different bytes fails with
/// [`BackupError::RestoreObjectConflict`]. The store must support atomic
/// conditional create.
#[derive(Clone)]
pub struct BlobStoreRestoreObjectSink {
    store: Arc<dyn BlobStore>,
    scope: RestoreKeyScope,
    max_concurrency: usize,
}

impl BlobStoreRestoreObjectSink {
    /// Creates a sink over the application's primary object blob store that
    /// writes only keys inside `scope`.
    #[must_use]
    pub fn new(store: Arc<dyn BlobStore>, scope: RestoreKeyScope) -> Self {
        Self {
            store,
            scope,
            max_concurrency: DEFAULT_OBJECT_CONCURRENCY,
        }
    }

    /// Caps how many object restores [`restore_objects`] may invoke on this
    /// sink concurrently. Defaults to [`DEFAULT_OBJECT_CONCURRENCY`] (8).
    /// Values below `1` are normalized to `1`.
    #[must_use]
    pub fn with_max_concurrency(mut self, max_concurrency: usize) -> Self {
        self.max_concurrency = max_concurrency.max(1);
        self
    }

    async fn create_only(
        &self,
        object: &BackupObjectRef,
        body: StorageByteStream,
    ) -> Result<(), BackupError> {
        self.check_restore_target(object)?;
        let key = &object.storage_key;
        let options = BlobPutOptions {
            content_type: object.mime_type.clone(),
        };
        let (wrapped_body, remaining_slot, eof) = recoverable_stream(body);
        if self
            .store
            .put_blob_if_not_exists(key, wrapped_body, options)
            .await?
            .is_some()
        {
            return Ok(());
        }
        // Key already existed; verify the existing live-store blob matches
        // expected size and SHA-256 so repeated restores stay idempotent and
        // conflicting content fails closed.
        let existing = self.store.get_blob(key).await?;
        let expected_size = object.size_bytes;
        if existing
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.size_bytes)
            .is_some_and(|actual| actual != expected_size)
        {
            return Err(BackupError::RestoreObjectConflict {
                storage_key: key.clone(),
            });
        }
        let existing_matches = match hash_stream_bounded(existing.body, expected_size).await? {
            Some((digest, actual_size)) => {
                actual_size == expected_size && digest == object.sha256_hex
            }
            None => false,
        };
        if !existing_matches {
            return Err(BackupError::RestoreObjectConflict {
                storage_key: key.clone(),
            });
        }
        // If the store returned `None` without draining the backup stream to
        // EOF, drain the remainder (bounded by the verified object size) so
        // the caller's digest check still observes EOF.
        if !eof.load(Ordering::SeqCst) {
            let remainder = remaining_slot
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(remainder) = remainder
                && hash_stream_bounded(StorageByteStream::new(remainder), expected_size)
                    .await?
                    .is_none()
            {
                return Err(BackupError::CapacityExceeded {
                    limit_bytes: expected_size,
                });
            }
        }
        Ok(())
    }
}

impl fmt::Debug for BlobStoreRestoreObjectSink {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BlobStoreRestoreObjectSink")
            .field("scope", &self.scope)
            .field("max_concurrency", &self.max_concurrency)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl RestoreObjectSink for BlobStoreRestoreObjectSink {
    fn max_concurrency(&self) -> usize {
        self.max_concurrency
    }

    fn check_restore_target(&self, object: &BackupObjectRef) -> Result<(), BackupError> {
        if self.scope.permits(&object.storage_key) {
            Ok(())
        } else {
            Err(BackupError::RestoreTargetRejected {
                storage_key: object.storage_key.clone(),
                reason: "outside the sink's restore key scope".to_string(),
            })
        }
    }

    async fn restore_object(
        &self,
        object: BackupObjectRef,
        bytes: Bytes,
    ) -> Result<(), BackupError> {
        self.create_only(&object, StorageByteStream::from_bytes(bytes))
            .await
    }

    async fn restore_object_stream(
        &self,
        object: BackupObjectRef,
        body: StorageByteStream,
    ) -> Result<(), BackupError> {
        self.create_only(&object, body).await
    }
}

type BoxedStorageStream = Pin<Box<dyn Stream<Item = Result<Bytes, StorageError>> + Send>>;

struct RecoverableStream {
    slot: Arc<Mutex<Option<BoxedStorageStream>>>,
    eof: Arc<AtomicBool>,
}

impl Stream for RecoverableStream {
    type Item = Result<Bytes, StorageError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let mut guard = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(inner) = guard.as_mut() else {
            return Poll::Ready(None);
        };
        match inner.as_mut().poll_next(cx) {
            Poll::Ready(None) => {
                self.eof.store(true, Ordering::SeqCst);
                *guard = None;
                Poll::Ready(None)
            }
            other => other,
        }
    }
}

fn recoverable_stream(
    body: StorageByteStream,
) -> (
    StorageByteStream,
    Arc<Mutex<Option<BoxedStorageStream>>>,
    Arc<AtomicBool>,
) {
    let hint = body.size_hint();
    let slot = Arc::new(Mutex::new(Some(body.into_inner())));
    let eof = Arc::new(AtomicBool::new(false));
    let wrapper = RecoverableStream {
        slot: Arc::clone(&slot),
        eof: Arc::clone(&eof),
    };
    let wrapped = match hint {
        Some(size) => StorageByteStream::with_size_hint(Box::pin(wrapper), size),
        None => StorageByteStream::new(Box::pin(wrapper)),
    };
    (wrapped, slot, eof)
}

/// Hashes `body` up to at most `max_bytes`.
///
/// Returns `Ok(None)` without draining the remainder as soon as the stream's
/// declared size hint or cumulative bytes exceed `max_bytes`.
async fn hash_stream_bounded(
    body: StorageByteStream,
    max_bytes: u64,
) -> Result<Option<(String, u64)>, BackupError> {
    if body.size_hint().is_some_and(|hint| hint > max_bytes) {
        return Ok(None);
    }
    let mut body = body.into_inner();
    let mut hasher = Sha256::new();
    let mut size = 0_u64;
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        let Some(next) = size.checked_add(chunk.len() as u64) else {
            return Ok(None);
        };
        if next > max_bytes {
            return Ok(None);
        }
        size = next;
        hasher.update(&chunk);
    }
    Ok(Some((format!("{:x}", hasher.finalize()), size)))
}

/// Applies `graphql-orm-storage` key rules to a live-store object key: no
/// empty, `.` or `..` segments, no absolute paths, backslashes or NUL bytes.
pub(crate) fn validate_storage_key(storage_key: &str) -> Result<(), BackupError> {
    validate_blob_key(storage_key).map_err(|_| BackupError::RestoreTargetRejected {
        storage_key: storage_key.to_string(),
        reason: "not a valid storage key".to_string(),
    })
}

/// Repository-side options for [`restore_snapshot_with_options`] and
/// [`restore_objects_with_options`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RestoreOptions {
    /// Whether restore takes the repository lock. The default,
    /// [`crate::RepositoryLockMode::Exclusive`], needs write access to the
    /// repository. Use
    /// [`crate::RepositoryLockMode::AssumeNoConcurrentWriters`] for read-only
    /// credentials, replicas or mounts, and read its risk first.
    pub lock_mode: crate::RepositoryLockMode,
    /// Repository lock settings used in exclusive mode.
    pub lock: RepositoryLockOptions,
    /// Cooperative cancellation. Restore stops before its next manifest,
    /// payload, apply call or object, releases the lock and fails with
    /// [`BackupError::Cancelled`] (inside [`BackupError::RestoreStageFailed`]
    /// for a database restore), or with [`BackupError::LockNotReleased`]
    /// wrapping that error if the release fails. Use it for host-side
    /// timeouts instead of dropping the future, which leaves the lock in
    /// place.
    pub cancellation: crate::BackupCancellation,
}

/// Controls whether [`restore_snapshot_with_config`] verifies referenced object
/// blobs before applying database stages.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum RestoreObjectVerification {
    /// Verify every unique object blob referenced by the manifest chain
    /// (digest, repository object limit, and any authenticated object-size
    /// ceiling) in the validation phase before writing to the database.
    ///
    /// This is the secure default.
    #[default]
    VerifyBeforeWrite,
    /// Skip downloading and verifying object blobs during database restore.
    ///
    /// Every database table and change payload in the chain is still verified
    /// before any write. Use this option only when the host verifies or
    /// restores objects separately (with [`crate::verify_manifest_and_objects`]
    /// or [`restore_objects`]) before publishing the staging database.
    SkipObjects,
}

/// Application- or module-supplied pre-restore validator for manifest metadata.
///
/// Called by [`restore_snapshot_with_config`] in [`RestoreFailurePhase::Validation`]
/// after authenticating the manifest chain and before payload verification,
/// target emptiness checks, or any database import.
///
/// Note that [`restore_objects`] does not run manifest metadata validators;
/// hosts restoring both database rows and object blobs should run
/// [`restore_snapshot_with_config`] (or dry-run it) before restoring objects.
pub trait RestoreMetadataValidator: Send + Sync + std::panic::RefUnwindSafe {
    /// Validates the authenticated metadata map carried by a manifest in the
    /// restore chain.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError::RestoreMetadataRejected`] (or another
    /// [`BackupError`]) to refuse the restore before any rows are imported.
    fn validate_restore_metadata(
        &self,
        metadata: &BTreeMap<String, String>,
    ) -> Result<(), BackupError>;
}

/// Extended options for [`restore_snapshot_with_config`].
#[derive(Clone)]
#[non_exhaustive]
pub struct RestoreSnapshotConfig {
    /// Lock and cancellation options shared with
    /// [`restore_snapshot_with_options`].
    pub restore: RestoreOptions,
    /// Whether to verify referenced object blobs before applying database
    /// stages. Defaults to [`RestoreObjectVerification::VerifyBeforeWrite`].
    pub object_verification: RestoreObjectVerification,
    /// Maximum number of concurrent payload and object checksum reads during
    /// preflight validation. Defaults to [`DEFAULT_OBJECT_CONCURRENCY`] (8).
    /// Values below `1` are normalized to `1`.
    pub blob_concurrency: usize,
    metadata_validators: Vec<Arc<dyn RestoreMetadataValidator>>,
}

impl fmt::Debug for RestoreSnapshotConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RestoreSnapshotConfig")
            .field("restore", &self.restore)
            .field("object_verification", &self.object_verification)
            .field("blob_concurrency", &self.blob_concurrency)
            .field("metadata_validator_count", &self.metadata_validators.len())
            .finish()
    }
}

impl PartialEq for RestoreSnapshotConfig {
    fn eq(&self, other: &Self) -> bool {
        self.restore == other.restore
            && self.object_verification == other.object_verification
            && self.blob_concurrency == other.blob_concurrency
            && self.metadata_validators.len() == other.metadata_validators.len()
            && self
                .metadata_validators
                .iter()
                .zip(&other.metadata_validators)
                .all(|(left, right)| Arc::ptr_eq(left, right))
    }
}

impl Eq for RestoreSnapshotConfig {}

impl Default for RestoreSnapshotConfig {
    fn default() -> Self {
        Self {
            restore: RestoreOptions::default(),
            object_verification: RestoreObjectVerification::VerifyBeforeWrite,
            blob_concurrency: DEFAULT_OBJECT_CONCURRENCY,
            metadata_validators: Vec::new(),
        }
    }
}

impl RestoreSnapshotConfig {
    /// Creates default snapshot restore configuration.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets lock and cancellation options.
    #[must_use]
    pub fn with_restore_options(mut self, restore: RestoreOptions) -> Self {
        self.restore = restore;
        self
    }

    /// Sets whether referenced object blobs are verified before database writes.
    #[must_use]
    pub fn with_object_verification(
        mut self,
        object_verification: RestoreObjectVerification,
    ) -> Self {
        self.object_verification = object_verification;
        self
    }

    /// Sets the maximum number of concurrent validation checksum reads.
    /// Values below `1` are normalized to `1`.
    #[must_use]
    pub fn with_blob_concurrency(mut self, blob_concurrency: usize) -> Self {
        self.blob_concurrency = blob_concurrency.max(1);
        self
    }

    /// Registers a pre-restore validator invoked on each authenticated
    /// manifest's metadata before any payload reads, target checks, or row
    /// imports run.
    #[must_use]
    pub fn with_metadata_validator(mut self, validator: Arc<dyn RestoreMetadataValidator>) -> Self {
        self.metadata_validators.push(validator);
        self
    }
}

/// Extended options for [`restore_objects_with_config`].
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct RestoreObjectsConfig {
    /// Lock and cancellation options shared with
    /// [`restore_objects_with_options`].
    pub restore: RestoreOptions,
    /// Maximum number of concurrent preflight checksum reads and sink restore
    /// calls. Defaults to [`DEFAULT_OBJECT_CONCURRENCY`] (8). Values below `1`
    /// are normalized to `1`. Effective sink concurrency is also capped by
    /// [`RestoreObjectSink::max_concurrency`].
    pub object_concurrency: usize,
}

impl Default for RestoreObjectsConfig {
    fn default() -> Self {
        Self {
            restore: RestoreOptions::default(),
            object_concurrency: DEFAULT_OBJECT_CONCURRENCY,
        }
    }
}

impl RestoreObjectsConfig {
    /// Creates default object restore configuration.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets lock and cancellation options.
    #[must_use]
    pub fn with_restore_options(mut self, restore: RestoreOptions) -> Self {
        self.restore = restore;
        self
    }

    /// Sets the maximum number of concurrent preflight checksum reads and sink
    /// restore calls. Values below `1` are normalized to `1`.
    #[must_use]
    pub fn with_object_concurrency(mut self, object_concurrency: usize) -> Self {
        self.object_concurrency = object_concurrency.max(1);
        self
    }
}

impl RestoreContext {
    /// Builds the default empty-database restore context.
    #[must_use]
    pub fn empty_database() -> Self {
        Self {
            mode: RestoreMode::EmptyDatabase,
            disable_policies: true,
            disable_change_journal: true,
        }
    }

    /// Builds a dry-run restore context.
    #[must_use]
    pub fn dry_run() -> Self {
        Self {
            mode: RestoreMode::DryRun,
            disable_policies: true,
            disable_change_journal: true,
        }
    }
}

/// Ensures an empty-target restore is only applied to an empty database.
///
/// # Errors
///
/// Returns [`BackupError::RestoreTargetNotEmpty`] when the context requires an
/// empty database and the target is not empty.
pub fn ensure_empty_restore_target(
    target_is_empty: bool,
    context: &RestoreContext,
) -> Result<(), BackupError> {
    match context.mode {
        RestoreMode::EmptyDatabase if target_is_empty => Ok(()),
        RestoreMode::EmptyDatabase => Err(BackupError::RestoreTargetNotEmpty),
        RestoreMode::DryRun => Ok(()),
    }
}

fn manifest_schema(manifest: &BackupSnapshotManifest) -> crate::GraphqlOrmBackupSchema {
    crate::GraphqlOrmBackupSchema {
        backend: manifest.database_backend.clone(),
        migration_version: manifest.graphql_orm_schema_version.clone(),
        schema_hash: manifest.graphql_orm_schema_hash.clone(),
    }
}

async fn verify_restore_schema(
    database: &dyn GraphqlOrmBackupAdapter,
    manifest: &BackupSnapshotManifest,
) -> Result<crate::GraphqlOrmBackupSchema, BackupError> {
    let backup = manifest_schema(manifest);
    let target = database.schema_snapshot().await?;
    backup.ensure_restore_compatible(&target.backend, &target.schema_hash)?;
    Ok(backup)
}

/// Restores a database snapshot chain through a `graphql-orm` backup adapter.
///
/// Before writing to the target database, this authenticates the entire
/// manifest chain, validates every table and change payload (streaming SHA-256
/// and stored-size ceiling, without full decode), verifies every unique
/// referenced object blob across the chain (digest, repository object limit,
/// and any authenticated object-size ceiling), and checks schema and target
/// emptiness. Use [`restore_snapshot_with_config`] with
/// [`RestoreObjectVerification::SkipObjects`] to opt out of pre-write object
/// blob verification when the host verifies or restores objects separately
/// before publishing the staging database.
///
/// In [`RestoreMode::DryRun`] this validates, verifies, downloads, decompresses,
/// and parses all database payloads without calling adapter restore methods.
///
/// Applying stages is not a whole-chain transaction. Earlier successful stages
/// may remain when a later stage fails, and an adapter apply failure can itself
/// be partial. Use a disposable staging database and publish it only after all
/// required database and object restore work succeeds. A progress report is not
/// permission to resume or retry in place; reconcile with the adapter or discard
/// the failed staging target and restart from an empty one. Cancellation or
/// dropping this future cannot return progress or roll back an active adapter
/// call; treat cancellation during apply as an unknown target outcome.
///
/// Restore holds the repository lock for its whole run, so a concurrent prune,
/// snapshot deletion or compaction cannot remove the payloads it reads. Taking
/// the lock needs write access. While another operation holds the lock it
/// fails in the validation phase with [`BackupError::RepositoryLocked`] as the
/// source. Use [`restore_snapshot_with_options`] to read a read-only
/// repository without the lock, or to cancel cooperatively. Dropping the
/// future leaves the lock in place with its owner record; see
/// [`crate::break_repository_lock`].
///
/// # Errors
///
/// Returns an adapter's backup and restore policy refusal before accessing the repository.
/// Returns [`BackupError::RestoreStageFailed`] with phase/progress metadata and
/// the original cause when locking, validation, payload preparation or adapter
/// apply fails, and [`BackupError::LockReleaseFailed`] if the restore completed
/// but the lock was not released.
/// Validation and preparation never apply their failing stage. Earlier completed
/// stages may remain after later preparation failure; failed apply may be partial.
/// The primary display does not interpolate adapter/provider error details.
pub async fn restore_snapshot(
    repository: &dyn BackupRepository,
    database: &dyn GraphqlOrmBackupAdapter,
    snapshot_id: Uuid,
    context: RestoreContext,
) -> Result<RestoreResult, BackupError> {
    restore_snapshot_with_config(
        repository,
        database,
        snapshot_id,
        context,
        &RestoreSnapshotConfig::default(),
    )
    .await
}

/// Restores a database snapshot chain with explicit lock and cancellation
/// options; [`restore_snapshot`] uses [`RestoreOptions::default`].
///
/// # Errors
///
/// As [`restore_snapshot`]. A cancelled restore fails with
/// [`BackupError::RestoreStageFailed`] whose source is
/// [`BackupError::Cancelled`] and whose progress lists the stages already
/// applied.
pub async fn restore_snapshot_with_options(
    repository: &dyn BackupRepository,
    database: &dyn GraphqlOrmBackupAdapter,
    snapshot_id: Uuid,
    context: RestoreContext,
    options: &RestoreOptions,
) -> Result<RestoreResult, BackupError> {
    let config = RestoreSnapshotConfig::default().with_restore_options(options.clone());
    restore_snapshot_with_config(repository, database, snapshot_id, context, &config).await
}

/// Restores a database snapshot chain with extended configuration, including
/// preflight concurrency and optional [`RestoreObjectVerification::SkipObjects`].
///
/// [`restore_snapshot`] and [`restore_snapshot_with_options`] use
/// [`RestoreSnapshotConfig::default`], which verifies every unique referenced
/// object blob before writing to the database.
///
/// # Errors
///
/// As [`restore_snapshot_with_options`].
pub async fn restore_snapshot_with_config(
    repository: &dyn BackupRepository,
    database: &dyn GraphqlOrmBackupAdapter,
    snapshot_id: Uuid,
    context: RestoreContext,
    config: &RestoreSnapshotConfig,
) -> Result<RestoreResult, BackupError> {
    database.ensure_backup_restore_allowed()?;
    let validation_error = |source| {
        restore_stage_error(
            snapshot_id,
            None,
            RestoreFailurePhase::Validation,
            &[],
            source,
        )
    };
    // Refuse before the lock write: without a key no manifest can be trusted.
    required_authenticator(repository).map_err(validation_error)?;
    if config.restore.lock_mode == crate::RepositoryLockMode::AssumeNoConcurrentWriters {
        return restore_snapshot_locked(repository, database, snapshot_id, context, config).await;
    }
    let lock = RepositoryLock::acquire_for(repository, &config.restore.lock, "restore")
        .await
        .map_err(validation_error)?;
    let result = restore_snapshot_locked(repository, database, snapshot_id, context, config).await;
    lock.finish(result, |_| None).await
}

/// The restore itself; the caller holds the lock or opted out of it.
async fn restore_snapshot_locked(
    repository: &dyn BackupRepository,
    database: &dyn GraphqlOrmBackupAdapter,
    snapshot_id: Uuid,
    context: RestoreContext,
    config: &RestoreSnapshotConfig,
) -> Result<RestoreResult, BackupError> {
    let options = &config.restore;
    let cancelled = |manifest: Option<Uuid>, phase, completed: &[Uuid]| {
        options
            .cancellation
            .check()
            .map_err(|source| restore_stage_error(snapshot_id, manifest, phase, completed, source))
    };
    cancelled(None, RestoreFailurePhase::Validation, &[])?;
    // `load_manifest_chain` authenticates every manifest in the chain, checks
    // repository binding once, validates every entry namespace, and checks
    // chain consistency.
    let chain = load_manifest_chain(repository, snapshot_id)
        .await
        .map_err(|source| {
            restore_stage_error(
                snapshot_id,
                None,
                RestoreFailurePhase::Validation,
                &[],
                source,
            )
        })?;
    for manifest in &chain {
        database
            .validate_restore_metadata(&manifest.metadata)
            .map_err(|source| {
                restore_stage_error(
                    snapshot_id,
                    Some(manifest.snapshot_id),
                    RestoreFailurePhase::Validation,
                    &[],
                    source,
                )
            })?;
        for validator in &config.metadata_validators {
            validator
                .validate_restore_metadata(&manifest.metadata)
                .map_err(|source| {
                    restore_stage_error(
                        snapshot_id,
                        Some(manifest.snapshot_id),
                        RestoreFailurePhase::Validation,
                        &[],
                        source,
                    )
                })?;
        }
    }
    let authenticator = required_authenticator(repository).map_err(|source| {
        restore_stage_error(
            snapshot_id,
            None,
            RestoreFailurePhase::Validation,
            &[],
            source,
        )
    })?;
    let concurrency = config.blob_concurrency.max(1);
    // Validate every database table and change payload across the entire chain
    // (streaming SHA-256 + stored-size ceiling, no decompression/JSON decode)
    // before any write so a corrupt or oversized later incremental never leaves
    // earlier stages applied to the target.
    crate::verify::verify_chain_database_payloads_unlocked(
        repository,
        &chain,
        concurrency,
        &options.cancellation,
    )
    .await
    .map_err(|(failed_manifest_id, source)| {
        restore_stage_error(
            snapshot_id,
            failed_manifest_id,
            RestoreFailurePhase::Validation,
            &[],
            source,
        )
    })?;
    if config.object_verification == RestoreObjectVerification::VerifyBeforeWrite {
        crate::verify::verify_chain_objects_with_manifest_id_unlocked(
            repository,
            &chain,
            authenticator,
            concurrency,
            &options.cancellation,
        )
        .await
        .map_err(|(failed_manifest_id, source)| {
            restore_stage_error(
                snapshot_id,
                failed_manifest_id,
                RestoreFailurePhase::Validation,
                &[],
                source,
            )
        })?;
    }

    let full_manifest = chain.first().ok_or_else(|| {
        restore_stage_error(
            snapshot_id,
            None,
            RestoreFailurePhase::Validation,
            &[],
            BackupError::InvalidManifestChain {
                reason: "manifest chain is empty".to_string(),
            },
        )
    })?;
    let full_id = full_manifest.snapshot_id;
    let backup_schema = verify_restore_schema(database, full_manifest)
        .await
        .map_err(|source| {
            restore_stage_error(
                snapshot_id,
                Some(full_id),
                RestoreFailurePhase::Validation,
                &[],
                source,
            )
        })?;

    let target_is_empty = match context.mode {
        RestoreMode::DryRun => true,
        RestoreMode::EmptyDatabase => {
            database.restore_target_is_empty().await.map_err(|source| {
                restore_stage_error(
                    snapshot_id,
                    Some(full_id),
                    RestoreFailurePhase::Validation,
                    &[],
                    source,
                )
            })?
        }
    };
    ensure_empty_restore_target(target_is_empty, &context).map_err(|source| {
        restore_stage_error(
            snapshot_id,
            Some(full_id),
            RestoreFailurePhase::Validation,
            &[],
            source,
        )
    })?;

    cancelled(Some(full_id), RestoreFailurePhase::Preparation, &[])?;
    let mut source =
        ManifestTableExportSource::new(repository, full_manifest, options.cancellation.clone())
            .map_err(|source_err| {
                restore_stage_error(
                    snapshot_id,
                    Some(full_id),
                    RestoreFailurePhase::Preparation,
                    &[],
                    source_err,
                )
            })?;
    let mut completed = Vec::new();
    let (full_table_count, full_row_count) = if matches!(context.mode, RestoreMode::DryRun) {
        for table_name in source.table_names() {
            let _ = source.take_table(&table_name).await.map_err(|source_err| {
                restore_stage_error(
                    snapshot_id,
                    Some(full_id),
                    RestoreFailurePhase::Preparation,
                    &completed,
                    source_err,
                )
            })?;
        }
        (source.tables_yielded, source.rows_yielded)
    } else {
        cancelled(Some(full_id), RestoreFailurePhase::Preparation, &completed)?;
        if let Err(err) = database
            .restore_full(backup_schema, &mut source, context.clone())
            .await
        {
            let phase = if source.source_failed && source.tables_yielded == 0 {
                RestoreFailurePhase::Preparation
            } else {
                RestoreFailurePhase::Apply
            };
            return Err(restore_stage_error(
                snapshot_id,
                Some(full_id),
                phase,
                &completed,
                err,
            ));
        }
        if let Some(detail) = source.source_failure_detail.take() {
            return Err(restore_stage_error(
                snapshot_id,
                Some(full_id),
                RestoreFailurePhase::Apply,
                &completed,
                BackupError::Database {
                    message: format!(
                        "restore_full returned Ok after table source failed: {detail}"
                    ),
                },
            ));
        }
        if !source.pending_entries.is_empty() {
            let remaining = source
                .pending_entries
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            return Err(restore_stage_error(
                snapshot_id,
                Some(full_id),
                RestoreFailurePhase::Apply,
                &completed,
                BackupError::Database {
                    message: format!(
                        "restore_full returned Ok without consuming all snapshot tables: {remaining}"
                    ),
                },
            ));
        }
        completed.push(full_id);
        (source.tables_yielded, source.rows_yielded)
    };

    let mut incremental_change_count = 0_u64;
    for manifest in chain.iter().skip(1) {
        cancelled(
            Some(manifest.snapshot_id),
            RestoreFailurePhase::Preparation,
            &completed,
        )?;
        let changes = load_change_exports(repository, manifest)
            .await
            .map_err(|source| {
                restore_stage_error(
                    snapshot_id,
                    Some(manifest.snapshot_id),
                    RestoreFailurePhase::Preparation,
                    &completed,
                    source,
                )
            })?;
        incremental_change_count += changes.len() as u64;
        if !matches!(context.mode, RestoreMode::DryRun) {
            cancelled(
                Some(manifest.snapshot_id),
                RestoreFailurePhase::Preparation,
                &completed,
            )?;
            database
                .restore_incremental(changes, context.clone())
                .await
                .map_err(|source| {
                    restore_stage_error(
                        snapshot_id,
                        Some(manifest.snapshot_id),
                        RestoreFailurePhase::Apply,
                        &completed,
                        source,
                    )
                })?;
            completed.push(manifest.snapshot_id);
        }
    }

    Ok(RestoreResult {
        manifest_chain_len: chain.len(),
        full_table_count,
        full_row_count,
        incremental_change_count,
    })
}

fn restore_stage_error(
    requested_snapshot_id: Uuid,
    failed_manifest_id: Option<Uuid>,
    phase: RestoreFailurePhase,
    completed_manifest_ids: &[Uuid],
    source: BackupError,
) -> BackupError {
    BackupError::RestoreStageFailed {
        progress: RestoreFailureProgress {
            requested_snapshot_id,
            failed_manifest_id,
            phase,
            completed_manifest_ids: completed_manifest_ids.to_vec(),
        },
        source: Box::new(source),
    }
}

/// Restores object blobs from a manifest through a caller-supplied sink.
///
/// Before any object is restored, the manifest is authenticated with the
/// repository's host key (it may come from anywhere, so it is checked again
/// here), every live-store key must pass `graphql-orm-storage` key validation,
/// and the sink's [`RestoreObjectSink::check_restore_target`] must accept
/// every object.
///
/// Historical object sizes are advisory. A streaming checksum/count preflight
/// supplies observed content size to the sink; restoring then reads the stream
/// again and verifies its checksum after sink consumption. No whole-object
/// buffering is required by this preflight, and existing manifests are not changed.
///
/// This is a separate boundary from database restore. Preflight checksum reads
/// and sink restore calls run with bounded concurrency (default
/// [`DEFAULT_OBJECT_CONCURRENCY`] = 8, capped by
/// [`RestoreObjectSink::max_concurrency`] and
/// [`RestoreObjectsConfig::object_concurrency`]). Sinks relying on the buffered
/// default of [`RestoreObjectSink::restore_object_stream`] may therefore hold
/// up to `concurrency × buffered_byte_limit()` bytes at once; lower concurrency
/// to `1` for non-reentrant or strictly sequential sinks.
///
/// After the first failure or cancellation, no new object writes are scheduled,
/// while writes already in flight are awaited before releasing the repository
/// lock. Earlier or sibling in-flight objects may therefore remain after a
/// failure, and the failing object can be partially written by a custom sink.
/// Checksum errors can be reported after sink writes. Use an owned staging
/// object namespace and publish only after all required verification and
/// database/object work succeeds; no cross-store rollback is provided.
///
/// Object restore holds the repository lock while it reads, like
/// [`restore_snapshot`]; the two calls take it separately. Use
/// [`restore_objects_with_options`] for read-only repositories or cooperative
/// cancellation, or [`restore_objects_with_config`] to also tune object
/// concurrency. Objects larger than
/// [`crate::BackupCapacityLimits::object_bytes`] are refused, on both reads,
/// before the sink receives more than the limit. Authenticated format-3
/// manifests also cap both reads at each entry's recorded `size_bytes` by
/// default unless the sealing key opted out through
/// [`crate::ManifestAuthenticator::without_object_size_limits_for_key`].
///
/// # Errors
///
/// Returns [`BackupError::ManifestAuthenticationRequired`] or an
/// authentication error before reading any object,
/// [`BackupError::RepositoryLocked`] while another operation holds the lock,
/// or [`BackupError::RestoreTargetRejected`] before restoring any object.
/// Otherwise returns [`BackupError`] if an object blob is missing, checksum
/// verification fails, or the sink rejects an object.
pub async fn restore_objects(
    repository: &dyn BackupRepository,
    manifest: &BackupSnapshotManifest,
    sink: &dyn RestoreObjectSink,
) -> Result<(), BackupError> {
    restore_objects_with_config(repository, manifest, sink, &RestoreObjectsConfig::default()).await
}

/// Restores object blobs with explicit lock and cancellation options;
/// [`restore_objects`] uses [`RestoreOptions::default`].
///
/// # Errors
///
/// As [`restore_objects`], and [`BackupError::Cancelled`] once cancelled.
pub async fn restore_objects_with_options(
    repository: &dyn BackupRepository,
    manifest: &BackupSnapshotManifest,
    sink: &dyn RestoreObjectSink,
    options: &RestoreOptions,
) -> Result<(), BackupError> {
    let config = RestoreObjectsConfig::default().with_restore_options(options.clone());
    restore_objects_with_config(repository, manifest, sink, &config).await
}

/// Restores object blobs with extended configuration, including bounded
/// concurrency tuning via [`RestoreObjectsConfig::object_concurrency`].
///
/// Effective sink concurrency is
/// `config.object_concurrency.max(1).min(sink.max_concurrency().max(1))`.
///
/// # Errors
///
/// As [`restore_objects_with_options`].
pub async fn restore_objects_with_config(
    repository: &dyn BackupRepository,
    manifest: &BackupSnapshotManifest,
    sink: &dyn RestoreObjectSink,
    config: &RestoreObjectsConfig,
) -> Result<(), BackupError> {
    let authenticator = required_authenticator(repository)?;
    verify_manifest_authenticity(authenticator, manifest)?;
    crate::manifest::verify_repository_binding(repository, manifest).await?;
    let enforce_object_sizes = authenticator.enforces_object_sizes(manifest);
    for object in &manifest.objects {
        validate_storage_key(&object.storage_key)?;
        sink.check_restore_target(&object_ref_from_entry(object))?;
    }
    if config.restore.lock_mode == crate::RepositoryLockMode::AssumeNoConcurrentWriters {
        return restore_objects_locked(repository, manifest, sink, config, enforce_object_sizes)
            .await;
    }
    let lock =
        RepositoryLock::acquire_for(repository, &config.restore.lock, "restore_objects").await?;
    let result =
        restore_objects_locked(repository, manifest, sink, config, enforce_object_sizes).await;
    lock.finish(result, |()| None).await
}

/// The object restore itself; the caller holds the lock or opted out of it.
async fn restore_objects_locked(
    repository: &dyn BackupRepository,
    manifest: &BackupSnapshotManifest,
    sink: &dyn RestoreObjectSink,
    config: &RestoreObjectsConfig,
    enforce_object_sizes: bool,
) -> Result<(), BackupError> {
    let options = &config.restore;
    options.cancellation.check()?;
    let object_limit = repository.capacity_limits().object_bytes;
    let cancellation = &options.cancellation;
    let preflight_concurrency = config.object_concurrency.max(1);
    let sink_concurrency = preflight_concurrency.min(sink.max_concurrency().max(1));

    // Deduplicate preflight checksum/size verification across identical
    // content keys in the manifest with bounded concurrency.
    let preflight_checks = crate::verify::deduplicate_object_checks(
        manifest
            .objects
            .iter()
            .map(|object| (object, enforce_object_sizes)),
        object_limit,
    )?;
    let observed_sizes = stream::iter(preflight_checks)
        .map(|(content_key, sha256, bounds)| async move {
            cancellation.check()?;
            let size = bounds
                .verify_checksum(repository, content_key.clone(), sha256)
                .await?;
            Ok::<_, BackupError>((content_key, size))
        })
        .buffer_unordered(preflight_concurrency)
        .try_collect::<std::collections::HashMap<String, u64>>()
        .await?;

    let observed_sizes = Arc::new(observed_sizes);
    let owned_objects = manifest.objects.clone();
    let cancellation = options.cancellation.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let outcomes = stream::iter(owned_objects)
        .map(|object| {
            let observed_sizes = Arc::clone(&observed_sizes);
            let cancellation = cancellation.clone();
            let stop = Arc::clone(&stop);
            async move {
                if cancellation.is_cancelled() || stop.load(Ordering::SeqCst) {
                    return None;
                }
                let outcome = restore_single_object(
                    repository,
                    sink,
                    object,
                    object_limit,
                    enforce_object_sizes,
                    &observed_sizes,
                    &cancellation,
                    &stop,
                )
                .await;
                if matches!(outcome, Some(Err(_))) {
                    stop.store(true, Ordering::SeqCst);
                }
                outcome
            }
        })
        .buffer_unordered(sink_concurrency)
        .collect::<Vec<_>>()
        .await;

    let mut skipped = false;
    for outcome in outcomes {
        match outcome {
            Some(Ok(())) => {}
            Some(Err(error)) => return Err(error),
            None => skipped = true,
        }
    }
    if skipped {
        return Err(BackupError::Cancelled);
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn restore_single_object(
    repository: &dyn BackupRepository,
    sink: &dyn RestoreObjectSink,
    object: ObjectBackupEntry,
    object_limit: BackupByteLimit,
    enforce_object_sizes: bool,
    observed_sizes: &std::collections::HashMap<String, u64>,
    cancellation: &crate::BackupCancellation,
    stop: &AtomicBool,
) -> Option<Result<(), BackupError>> {
    let bounds = match crate::verify::ObjectReadBounds::new(
        object_limit,
        enforce_object_sizes.then_some(object.size_bytes),
    ) {
        Ok(bounds) => bounds,
        Err(error) => return Some(Err(error)),
    };
    let mut reference = object_ref_from_entry(&object);
    let restore_limit = if let Some(&observed_size) = observed_sizes.get(&object.content_key) {
        reference.size_bytes = observed_size;
        bounds.limit.min(BackupByteLimit::Bytes(observed_size))
    } else {
        bounds.limit
    };
    let source = match bounds.open(repository, &object.content_key).await {
        Ok(source) => source,
        Err(error) => return Some(Err(error)),
    };
    if let Some(hint) = source.size_hint()
        && let Err(error) = restore_limit.check(hint)
    {
        return Some(Err(error));
    }
    // Stop before invoking the sink if cancellation or a sibling failure landed
    // while opening the repository stream.
    if cancellation.is_cancelled() || stop.load(Ordering::SeqCst) {
        return None;
    }
    // The repository may serve different bytes on this second read. The
    // stream fails at its end on a digest mismatch, so a conditional create
    // aborts before committing and no forged object reaches the sink's store.
    // It is also capped at the effective object ceiling, so oversized bytes
    // never reach the sink.
    let (stream, outcome) = digest_checked_stream(
        source,
        object.content_key.clone(),
        object.sha256_hex.clone(),
        restore_limit,
    );
    let restored = sink.restore_object_stream(reference, stream).await;
    let outcome = match outcome.lock() {
        Ok(outcome) => outcome.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    };
    Some(match (outcome, restored) {
        (DigestOutcome::TooLarge(limit_bytes), _) => {
            Err(BackupError::CapacityExceeded { limit_bytes })
        }
        (DigestOutcome::Mismatch(actual), _) => Err(BackupError::ChecksumMismatch {
            key: object.content_key,
            expected: object.sha256_hex,
            actual,
        }),
        (_, Err(error)) => Err(error),
        (DigestOutcome::Verified, Ok(())) => Ok(()),
        (DigestOutcome::Pending, Ok(())) => {
            // A sink that stops reading early never saw the digest check.
            Err(BackupError::ChecksumMismatch {
                key: object.content_key,
                expected: object.sha256_hex,
                actual: "unverified: the sink did not read the whole object".to_string(),
            })
        }
    })
}

#[derive(Clone, Debug)]
enum DigestOutcome {
    Pending,
    Verified,
    Mismatch(String),
    /// The stream passed this object limit and was cut off.
    TooLarge(u64),
}

/// Wraps a body so it yields an error instead of ending when its SHA-256 does
/// not match `expected`. Every bundled `BlobStore` discards a write whose body
/// fails before the end, without making it readable at its key: local storage
/// and SMB write a temporary file and publish it only after the whole body,
/// and S3 drains the body before its committing request. It also fails,
/// before yielding the chunk, once the body passes `limit`.
fn digest_checked_stream(
    source: StorageByteStream,
    key: String,
    expected: String,
    limit: BackupByteLimit,
) -> (StorageByteStream, Arc<std::sync::Mutex<DigestOutcome>>) {
    let outcome = Arc::new(std::sync::Mutex::new(DigestOutcome::Pending));
    let shared = Arc::clone(&outcome);
    let stream = futures_util::stream::unfold(
        Some((source.into_inner(), Sha256::new(), 0_u64)),
        move |state| {
            let shared = Arc::clone(&shared);
            let key = key.clone();
            let expected = expected.clone();
            async move {
                let (mut inner, mut hasher, seen) = state?;
                match inner.next().await {
                    Some(Ok(chunk)) => {
                        let seen = seen.saturating_add(chunk.len() as u64);
                        if let BackupByteLimit::Bytes(limit_bytes) = limit
                            && seen > limit_bytes
                        {
                            let mut outcome = match shared.lock() {
                                Ok(outcome) => outcome,
                                Err(poisoned) => poisoned.into_inner(),
                            };
                            *outcome = DigestOutcome::TooLarge(limit_bytes);
                            return Some((
                                Err(graphql_orm_storage::StorageError::PreconditionFailed {
                                    key,
                                    condition: "object exceeds the configured object limit"
                                        .to_string(),
                                }),
                                None,
                            ));
                        }
                        hasher.update(&chunk);
                        Some((Ok(chunk), Some((inner, hasher, seen))))
                    }
                    Some(Err(error)) => Some((Err(error), None)),
                    None => {
                        let actual = format!("{:x}", hasher.finalize());
                        let matched = actual == expected;
                        let mut outcome = match shared.lock() {
                            Ok(outcome) => outcome,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                        if matched {
                            *outcome = DigestOutcome::Verified;
                            None
                        } else {
                            *outcome = DigestOutcome::Mismatch(actual);
                            Some((
                                Err(graphql_orm_storage::StorageError::PreconditionFailed {
                                    key,
                                    condition: "content does not match the manifest digest"
                                        .to_string(),
                                }),
                                None,
                            ))
                        }
                    }
                }
            }
        },
    );
    (StorageByteStream::new(Box::pin(stream)), outcome)
}

struct ManifestTableExportSource<'a> {
    repository: &'a dyn BackupRepository,
    manifest: &'a BackupSnapshotManifest,
    ordered_names: Vec<String>,
    pending_entries: BTreeMap<String, TableBackupEntry>,
    stage_bytes: u64,
    tables_yielded: u64,
    rows_yielded: u64,
    source_failed: bool,
    source_failure_detail: Option<String>,
    cancellation: crate::BackupCancellation,
}

impl<'a> ManifestTableExportSource<'a> {
    fn new(
        repository: &'a dyn BackupRepository,
        manifest: &'a BackupSnapshotManifest,
        cancellation: crate::BackupCancellation,
    ) -> Result<Self, BackupError> {
        let mut pending_entries = BTreeMap::new();
        let mut ordered_names = Vec::with_capacity(manifest.database.tables.len());
        for entry in &manifest.database.tables {
            if pending_entries
                .insert(entry.table_name.clone(), entry.clone())
                .is_some()
            {
                return Err(BackupError::InvalidManifestEntry {
                    snapshot_id: manifest.snapshot_id,
                    reason: format!("manifest lists table {} more than once", entry.table_name),
                });
            }
            ordered_names.push(entry.table_name.clone());
        }
        Ok(Self {
            repository,
            manifest,
            ordered_names,
            pending_entries,
            stage_bytes: 0,
            tables_yielded: 0,
            rows_yielded: 0,
            source_failed: false,
            source_failure_detail: None,
            cancellation,
        })
    }
}

#[async_trait]
impl BackupTableExportSource for ManifestTableExportSource<'_> {
    fn table_names(&self) -> Vec<String> {
        self.ordered_names.clone()
    }

    async fn take_table(
        &mut self,
        table_name: &str,
    ) -> Result<Option<BackupTableExport>, BackupError> {
        if let Err(err) = self.cancellation.check() {
            self.source_failed = true;
            self.source_failure_detail = Some(err.to_string());
            return Err(err);
        }
        let Some(entry) = self.pending_entries.remove(table_name) else {
            return Ok(None);
        };
        let rows = match load_jsonl_entries(
            self.repository,
            self.manifest,
            &entry,
            &mut self.stage_bytes,
        )
        .await
        {
            Ok(rows) => rows,
            Err(err) => {
                self.source_failed = true;
                self.source_failure_detail = Some(err.to_string());
                return Err(err);
            }
        };
        self.tables_yielded += 1;
        self.rows_yielded += rows.len() as u64;
        Ok(Some(BackupTableExport {
            table_name: entry.table_name,
            rows,
        }))
    }
}

pub(crate) async fn load_table_exports(
    repository: &dyn BackupRepository,
    manifest: &BackupSnapshotManifest,
) -> Result<Vec<BackupTableExport>, BackupError> {
    let mut exports = Vec::new();
    let mut stage_bytes = 0_u64;
    for table in &manifest.database.tables {
        let rows = load_jsonl_entries(repository, manifest, table, &mut stage_bytes).await?;
        exports.push(BackupTableExport {
            table_name: table.table_name.clone(),
            rows,
        });
    }
    Ok(exports)
}

pub(crate) async fn load_change_exports(
    repository: &dyn BackupRepository,
    manifest: &BackupSnapshotManifest,
) -> Result<Vec<BackupChangeExport>, BackupError> {
    let mut changes = Vec::new();
    let mut stage_bytes = 0_u64;
    for table in &manifest.database.changes {
        changes.extend(load_jsonl_entries(repository, manifest, table, &mut stage_bytes).await?);
    }
    Ok(changes)
}

fn object_ref_from_entry(entry: &ObjectBackupEntry) -> BackupObjectRef {
    BackupObjectRef {
        object_id: entry.object_id,
        storage_key: entry.storage_key.clone(),
        sha256_hex: entry.sha256_hex.clone(),
        size_bytes: entry.size_bytes,
        mime_type: entry.mime_type.clone(),
    }
}
