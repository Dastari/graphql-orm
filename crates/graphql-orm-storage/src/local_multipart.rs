//! Local filesystem multipart uploads.
//!
//! Each upload is a directory `<root>/.graphql-orm-storage/multipart/<id>/`
//! holding `manifest.json`, one data file per stored part and one receipt per
//! part number pointing at its data file. Every file is written to a temporary
//! name, fsynced and renamed into place, so a crash leaves either the previous
//! or the new state. Staged parts survive a restart.
//!
//! Every staging file is reached the way the rest of local storage reaches
//! its files: from the root, one component at a time relative to held
//! directory handles, never following a link. A manifest, receipt or part
//! file that is a link, or that shares its data with another hard link, is
//! refused with `InvalidStorageKey`, so completion never assembles bytes
//! from outside the store.
//!
//! Receipt commits, completion and abort hold an exclusive advisory lock on
//! `<id>.lock` beside the directory. The operating system releases it when a
//! process exits, so a crash never leaves an upload locked. A part upload,
//! completion or abort that waited for the lock re-checks that the upload
//! still exists, which gives a completion racing an abort exactly one outcome.

use std::{
    collections::VecDeque,
    io::{Read, Write},
    path::Path,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

use crate::key::temp_file_name;
use crate::local::{
    DurabilityStep, INTERNAL_STORAGE_DIR, LocalStorageBackend, check_leaf, fs_error, sync_dir,
    trace, trace_published,
};
use crate::local_fs::{Dir, Kind};
use crate::multipart::{check_handle, check_part_number, multipart_error, verify_receipts};
use crate::{
    BlobWriteOutcome, IncompleteMultipartPage, IncompleteMultipartUpload, MultipartBlobStore,
    MultipartCompleteOutcome, MultipartErrorKind, MultipartLimits, MultipartStartOptions,
    MultipartUploadHandle, PartReceipt, StorageBackend, StorageByteStream, StorageError,
    validate_blob_key,
};

const MULTIPART_DIR: &str = "multipart";
/// The uploads directory below the root.
const UPLOADS: [&str; 2] = [INTERNAL_STORAGE_DIR, MULTIPART_DIR];
const MANIFEST: &str = "manifest.json";
const MANIFEST_FORMAT: u8 = 1;
/// Maximum number of concurrent part receipts committed in one lock + dir-sync batch.
const MAX_COMMIT_BATCH: usize = 64;
/// Largest local part by default; only S3 imposes a minimum part size.
pub(crate) const DEFAULT_MAX_PART_SIZE: u64 = 5 * 1024 * 1024 * 1024;

/// Per-upload group committer that batches concurrent part receipt renames and
/// coalesces redundant pre-receipt directory syncs while preserving strict
/// crash-safety ordering.
#[derive(Debug, Default)]
pub(crate) struct UploadCommitBatcher {
    state: Mutex<CommitBatcherState>,
}

#[derive(Debug, Default)]
struct CommitBatcherState {
    leader_active: bool,
    /// Monotonically increasing ticket allocated immediately before each
    /// `sync_dir(&dir)` starts.
    sync_started: u64,
    /// Highest `sync_started` ticket whose `sync_dir(&dir)` call succeeded.
    sync_completed: u64,
    #[cfg(all(test, unix))]
    in_batch: usize,
    pending: VecDeque<PendingPartCommit>,
}

struct PendingPartCommit {
    key: String,
    part_number: u32,
    data_file: String,
    temp_receipt: String,
    /// A `sync_dir(&dir)` whose start ticket is at least `data_sync_needed`
    /// started strictly after `data_file` was created and synced.
    data_sync_needed: u64,
    reply: tokio::sync::oneshot::Sender<Result<(), StorageError>>,
}

impl std::fmt::Debug for PendingPartCommit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PendingPartCommit")
            .field("part_number", &self.part_number)
            .field("data_sync_needed", &self.data_sync_needed)
            .finish_non_exhaustive()
    }
}

impl UploadCommitBatcher {
    pub(crate) fn is_active(&self) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.leader_active || !state.pending.is_empty()
    }

    #[cfg(all(test, unix))]
    pub(crate) fn submitted_len(&self) -> usize {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.pending.len() + state.in_batch
    }

    /// Returns the smallest `sync_dir` start ticket guaranteed to begin strictly
    /// after this call (and therefore strictly after the caller created and
    /// synced its staged part data file).
    fn ticket_after_create(&self) -> u64 {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.sync_started.saturating_add(1)
    }

    fn needs_dir_sync(&self, needed_ticket: u64) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.sync_completed < needed_ticket
    }

    fn begin_dir_sync(&self) -> u64 {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.sync_started = state.sync_started.saturating_add(1);
        state.sync_started
    }

    fn finish_dir_sync(&self, ticket: u64) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.sync_completed = state.sync_completed.max(ticket);
    }
}

struct LeaderGuard {
    batcher: Arc<UploadCommitBatcher>,
    disarmed: bool,
}

impl LeaderGuard {
    fn new(batcher: Arc<UploadCommitBatcher>) -> Self {
        Self {
            batcher,
            disarmed: false,
        }
    }

    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for LeaderGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            let mut state = self
                .batcher
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.leader_active = false;
            #[cfg(all(test, unix))]
            {
                state.in_batch = 0;
            }
            // Dropping queued waiters closes their oneshot channels so callers
            // receive an error instead of hanging if a blocking task panics.
            state.pending.clear();
        }
    }
}

fn clone_io_error(source: &std::io::Error) -> std::io::Error {
    match source.raw_os_error() {
        Some(code) => std::io::Error::from_raw_os_error(code),
        None => std::io::Error::new(source.kind(), source.to_string()),
    }
}

fn clone_storage_error_for_key(error: &StorageError, key: &str) -> StorageError {
    match error {
        StorageError::SingleAttemptFailed { source } => {
            StorageError::single_attempt(clone_storage_error_for_key(source, key))
        }
        StorageError::UnsupportedOperation { operation } => StorageError::UnsupportedOperation {
            operation: operation.clone(),
        },
        StorageError::UnsupportedBackend { backend } => StorageError::UnsupportedBackend {
            backend: backend.clone(),
        },
        StorageError::Provider {
            backend,
            message,
            retryable,
        } => StorageError::Provider {
            backend: backend.clone(),
            message: message.clone(),
            retryable: *retryable,
        },
        StorageError::RemoteProvider {
            backend,
            kind,
            operation,
            message,
            retryable,
        } => StorageError::RemoteProvider {
            backend: backend.clone(),
            kind: *kind,
            operation: operation.clone(),
            message: message.clone(),
            retryable: *retryable,
        },
        StorageError::InvalidStorageKey { .. } => StorageError::InvalidStorageKey {
            key: key.to_string(),
        },
        StorageError::MissingBlob { .. } => StorageError::MissingBlob {
            key: key.to_string(),
        },
        StorageError::PreconditionFailed { condition, .. } => StorageError::PreconditionFailed {
            key: key.to_string(),
            condition: condition.clone(),
        },
        StorageError::Multipart { kind, .. } => multipart_error(key, *kind),
        StorageError::MissingParent { path } => StorageError::MissingParent { path: path.clone() },
        StorageError::Io { path, source } => StorageError::io(path, clone_io_error(source)),
    }
}

fn cleanup_uncommitted_part(dir: &Dir, item: &PendingPartCommit) {
    let _ = dir.remove_file(&item.temp_receipt);
    let _ = dir.remove_file(&item.data_file);
}

fn fail_uncommitted_batch(dir: &Dir, batch: Vec<PendingPartCommit>, error: &StorageError) {
    for item in batch {
        cleanup_uncommitted_part(dir, &item);
        let cloned = clone_storage_error_for_key(error, &item.key);
        let _ = item.reply.send(Err(cloned));
    }
}

fn run_commit_batches(
    batcher: Arc<UploadCommitBatcher>,
    uploads: Arc<Dir>,
    dir: Arc<Dir>,
    lock: String,
) {
    let mut guard = LeaderGuard::new(Arc::clone(&batcher));
    loop {
        let mut batch = Vec::new();
        {
            let mut state = batcher
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while batch.len() < MAX_COMMIT_BATCH {
                let Some(item) = state.pending.pop_front() else {
                    break;
                };
                batch.push(item);
            }
            if batch.is_empty() {
                state.leader_active = false;
                #[cfg(all(test, unix))]
                {
                    state.in_batch = 0;
                }
                guard.disarm();
                return;
            }
            #[cfg(all(test, unix))]
            {
                state.in_batch = batch.len();
            }
        }

        let mut active = Vec::with_capacity(batch.len());
        for item in batch {
            if item.reply.is_closed() {
                cleanup_uncommitted_part(&dir, &item);
            } else {
                active.push(item);
            }
        }
        if active.is_empty() {
            continue;
        }

        let first_key = active[0].key.clone();
        let lock_path = uploads.child_path(&lock);
        let lock_file = match uploads.open_or_create(&lock) {
            Ok(file) => file,
            Err(error) => {
                let mapped = fs_error(error, &first_key, &lock_path);
                fail_uncommitted_batch(&dir, active, &mapped);
                continue;
            }
        };
        if let Err(error) = lock_file.lock() {
            let mapped = StorageError::io(&lock_path, error);
            fail_uncommitted_batch(&dir, active, &mapped);
            continue;
        }

        let manifest = match read_manifest(&dir, &first_key) {
            Ok(Some(manifest)) => manifest,
            Ok(None) => {
                for item in active {
                    cleanup_uncommitted_part(&dir, &item);
                    let err = multipart_error(&item.key, MultipartErrorKind::UnknownUpload);
                    let _ = item.reply.send(Err(err));
                }
                drop(lock_file);
                continue;
            }
            Err(error) => {
                fail_uncommitted_batch(&dir, active, &error);
                drop(lock_file);
                continue;
            }
        };

        let mut valid = Vec::with_capacity(active.len());
        for item in active {
            if manifest.key != item.key {
                cleanup_uncommitted_part(&dir, &item);
                let err = multipart_error(&item.key, MultipartErrorKind::UnknownUpload);
                let _ = item.reply.send(Err(err));
            } else {
                valid.push(item);
            }
        }
        if valid.is_empty() {
            drop(lock_file);
            continue;
        }

        // Ensure every staged part data file's directory entry is durable
        // before any receipt in this batch is renamed to point at it. A prior
        // `sync_dir(&dir)` that started after the newest data file was created
        // already satisfies this ordering.
        let max_needed = valid
            .iter()
            .map(|item| item.data_sync_needed)
            .max()
            .unwrap_or(0);
        if batcher.needs_dir_sync(max_needed) {
            let ticket = batcher.begin_dir_sync();
            match sync_dir(&dir) {
                Ok(()) => batcher.finish_dir_sync(ticket),
                Err(error) => {
                    fail_uncommitted_batch(&dir, valid, &error);
                    drop(lock_file);
                    continue;
                }
            }
        }

        let mut renamed = Vec::with_capacity(valid.len());
        let mut superseded_data_files = Vec::new();
        for item in valid {
            let receipt_name = part_receipt_name(item.part_number);
            // The previous receipt is only needed to reclaim superseded data.
            // Keep allowing a replacement even if that receipt is damaged.
            let previous = read_file(&dir, &receipt_name, &item.key)
                .inspect_err(|_| {
                    tracing::warn!("local multipart replacement could not read the old receipt")
                })
                .ok()
                .flatten()
                .and_then(|bytes| {
                    serde_json::from_slice::<StoredPart>(&bytes)
                        .inspect_err(|_| {
                            tracing::warn!(
                                "local multipart replacement could not decode the old receipt"
                            )
                        })
                        .ok()
                });
            let temp_path = dir.child_path(&item.temp_receipt);
            let receipt_path = dir.child_path(&receipt_name);
            match dir.rename(&item.temp_receipt, &receipt_name) {
                Ok(()) => {
                    trace_published(Some(&temp_path), &receipt_path);
                    if let Some(previous) = previous
                        && previous.receipt.part_number == item.part_number
                        && is_valid_part_data_file(&previous.data_file, item.part_number)
                        && previous.data_file != item.data_file
                    {
                        superseded_data_files.push(previous.data_file);
                    }
                    renamed.push(item);
                }
                Err(source) => {
                    cleanup_uncommitted_part(&dir, &item);
                    let _ = item
                        .reply
                        .send(Err(StorageError::io(&receipt_path, source)));
                }
            }
        }

        if !renamed.is_empty() {
            let ticket = batcher.begin_dir_sync();
            match sync_dir(&dir) {
                Ok(()) => {
                    batcher.finish_dir_sync(ticket);
                    // Only remove superseded data files once the replacement
                    // receipts are durably persisted in the directory.
                    for old_data_file in superseded_data_files {
                        let _ = dir.remove_file(&old_data_file);
                    }
                    for item in renamed {
                        let _ = item.reply.send(Ok(()));
                    }
                }
                Err(error) => {
                    // Renames already ran; keep both old and new data files so
                    // neither receipt state can become dangling on a crash.
                    for item in renamed {
                        let cloned = clone_storage_error_for_key(&error, &item.key);
                        let _ = item.reply.send(Err(cloned));
                    }
                }
            }
        }

        drop(lock_file);
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format_version: u8,
    key: String,
    content_type: Option<String>,
    if_not_exists: bool,
    started_at_unix: i64,
}

#[derive(Serialize)]
struct StoredPart {
    receipt: PartReceipt,
    data_file: String,
}

impl<'de> Deserialize<'de> for StoredPart {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RawStoredPart {
            receipt: PartReceipt,
            data_file: String,
        }
        let raw = RawStoredPart::deserialize(deserializer)?;
        if !is_valid_part_data_file(&raw.data_file, raw.receipt.part_number) {
            return Err(serde::de::Error::custom(
                "part receipt data_file must match part-<5 digits>.<canonical-uuid>.data",
            ));
        }
        Ok(Self {
            receipt: raw.receipt,
            data_file: raw.data_file,
        })
    }
}

/// Validates that `name` is an exact single-component staged part data filename
/// for `part_number`: `part-<5 digits>.<canonical-lowercase-uuid>.data`.
fn is_valid_part_data_file(name: &str, part_number: u32) -> bool {
    if part_number == 0
        || part_number > crate::MULTIPART_MAX_PART_NUMBER
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return false;
    }
    let expected_prefix = format!("part-{part_number:05}.");
    let Some(rest) = name.strip_prefix(&expected_prefix) else {
        return false;
    };
    let Some(uuid_str) = rest.strip_suffix(".data") else {
        return false;
    };
    Uuid::parse_str(uuid_str).is_ok_and(|uuid| uuid.hyphenated().to_string() == uuid_str)
}

/// The held uploads directory and the upload's own directory in it.
struct Upload {
    uploads: Arc<Dir>,
    dir: Arc<Dir>,
}

impl LocalStorageBackend {
    /// The upload's identifier. Identifiers are v4 UUIDs in their canonical
    /// form, so a handle can never name a path outside the uploads
    /// directory.
    fn upload_id(&self, handle: &MultipartUploadHandle) -> Result<String, StorageError> {
        check_handle(handle, StorageBackend::Local)?;
        let id = Uuid::parse_str(&handle.upload_id)
            .map_err(|_| multipart_error(&handle.key, MultipartErrorKind::UnknownUpload))?;
        let id = id.hyphenated().to_string();
        if id != handle.upload_id {
            return Err(multipart_error(
                &handle.key,
                MultipartErrorKind::UnknownUpload,
            ));
        }
        Ok(id)
    }

    /// The uploads directory, or `None` when no upload was ever started.
    fn uploads_blocking(&self, key: &str) -> Result<Option<Arc<Dir>>, StorageError> {
        Ok(self.open_dir_blocking(&UPLOADS, key)?.map(Arc::new))
    }

    /// The upload `id`, or `None` when it does not exist.
    fn upload_blocking(&self, id: &str, key: &str) -> Result<Option<Upload>, StorageError> {
        let Some(uploads) = self.uploads_blocking(key)? else {
            return Ok(None);
        };
        let dir = uploads
            .child_dir(id)
            .map_err(|error| fs_error(error, key, &uploads.child_path(id)))?;
        Ok(dir.map(|dir| Upload {
            uploads,
            dir: Arc::new(dir),
        }))
    }
}

fn lock_name(id: &str) -> String {
    format!("{id}.lock")
}

fn part_receipt_name(part_number: u32) -> String {
    format!("part-{part_number:05}.json")
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> StorageError + '_ {
    move |source| StorageError::io(path, source)
}

fn not_found(path: &Path) -> StorageError {
    StorageError::io(path, std::io::ErrorKind::NotFound.into())
}

pub(crate) fn join_error(error: tokio::task::JoinError) -> StorageError {
    StorageError::Provider {
        backend: StorageBackend::Local.as_str().to_string(),
        message: format!("local storage task failed: {error}"),
        retryable: false,
    }
}

fn json_error(error: serde_json::Error) -> StorageError {
    StorageError::Provider {
        backend: StorageBackend::Local.as_str().to_string(),
        message: format!("local multipart record is invalid: {error}"),
        retryable: false,
    }
}

/// Write `bytes` to a unique temporary file in `dir` and fsync its contents.
fn write_temp_file(dir: &Dir, bytes: &[u8]) -> Result<String, StorageError> {
    let temp = format!(".{}.tmp", Uuid::new_v4());
    let temp_path = dir.child_path(&temp);
    let result = (|| {
        let mut file = dir.create_new(&temp).map_err(io(&temp_path))?;
        file.write_all(bytes).map_err(io(&temp_path))?;
        file.sync_all().map_err(io(&temp_path))?;
        trace(DurabilityStep::FileSynced, &temp_path);
        Ok(())
    })();
    if result.is_err() {
        // Best-effort cleanup preserves the write error.
        let _ = dir.remove_file(&temp);
    }
    result.map(|()| temp)
}

/// Write `bytes` to `name` in `dir` through a fsynced temporary file and an
/// atomic rename.
fn write_durably(dir: &Dir, name: &str, bytes: &[u8]) -> Result<(), StorageError> {
    let temp = write_temp_file(dir, bytes)?;
    let temp_path = dir.child_path(&temp);
    let path = dir.child_path(name);
    let result = (|| {
        dir.rename(&temp, name).map_err(io(&path))?;
        trace_published(Some(&temp_path), &path);
        sync_dir(dir)
    })();
    if result.is_err() {
        // Best-effort cleanup preserves the receipt write error.
        let _ = dir.remove_file(&temp);
    }
    result
}

/// Run `operation` while holding the upload's exclusive lock.
async fn locked<T: Send + 'static>(
    uploads: Arc<Dir>,
    lock: String,
    key: String,
    operation: impl FnOnce() -> Result<T, StorageError> + Send + 'static,
) -> Result<T, StorageError> {
    tokio::task::spawn_blocking(move || {
        let path = uploads.child_path(&lock);
        let file = uploads
            .open_or_create(&lock)
            .map_err(|error| fs_error(error, &key, &path))?;
        file.lock().map_err(io(&path))?;
        let result = operation();
        drop(file);
        result
    })
    .await
    .map_err(join_error)?
}

/// Reads the whole regular file `name` in `dir` without following a link,
/// or `None` when it does not exist.
fn read_file(dir: &Dir, name: &str, key: &str) -> Result<Option<Vec<u8>>, StorageError> {
    let path = dir.child_path(name);
    let Some(mut file) = dir
        .open_read(name)
        .map_err(|error| fs_error(error, key, &path))?
    else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(io(&path))?;
    Ok(Some(bytes))
}

fn read_manifest(dir: &Dir, key: &str) -> Result<Option<Manifest>, StorageError> {
    match read_file(dir, MANIFEST, key)? {
        Some(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(json_error),
        None => Ok(None),
    }
}

fn read_stored_parts(dir: &Dir, key: &str) -> Result<Vec<StoredPart>, StorageError> {
    let mut parts = Vec::new();
    let entries = match dir.entries() {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(parts),
        Err(source) => return Err(StorageError::io(dir.path(), source)),
    };
    for entry in entries {
        let Some(name) = entry.name.to_str() else {
            continue;
        };
        if !(name.starts_with("part-") && name.ends_with(".json")) {
            continue;
        }
        // A receipt that is a link, or anything but a regular file, is
        // refused by the read below rather than skipped.
        let Some(bytes) = read_file(dir, name, key)? else {
            continue;
        };
        let part: StoredPart = serde_json::from_slice(&bytes).map_err(json_error)?;
        if part_receipt_name(part.receipt.part_number) != name {
            return Err(StorageError::Provider {
                backend: StorageBackend::Local.as_str().to_string(),
                message: "local multipart receipt part number does not match its filename"
                    .to_string(),
                retryable: false,
            });
        }
        parts.push(part);
    }
    parts.sort_by_key(|part: &StoredPart| part.receipt.part_number);
    Ok(parts)
}

/// Opens the regular file `name` in `dir` for reading without following a
/// link; a missing file is an error.
fn open_existing(dir: &Dir, name: &str, key: &str) -> Result<std::fs::File, StorageError> {
    let path = dir.child_path(name);
    dir.open_read(name)
        .map_err(|error| fs_error(error, key, &path))?
        .ok_or_else(|| not_found(&path))
}

/// Size and lowercase hex SHA-256 of an existing file.
fn file_digest(dir: &Dir, name: &str, key: &str) -> Result<(u64, String), StorageError> {
    let path = dir.child_path(name);
    let mut input = open_existing(dir, name, key)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    let mut size = 0_u64;
    loop {
        let read = input.read(&mut buffer).map_err(io(&path))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        size += read as u64;
    }
    Ok((size, format!("{:x}", hasher.finalize())))
}

/// Stream a part into the new file `name` in `dir`, hashing it and refusing
/// it once it exceeds `max`.
async fn write_part(
    key: &str,
    dir: Arc<Dir>,
    name: String,
    body: StorageByteStream,
    max: u64,
) -> Result<(u64, String), StorageError> {
    let path = dir.child_path(&name);
    let file = tokio::task::spawn_blocking(move || dir.create_new(&name))
        .await
        .map_err(join_error)?
        .map_err(io(&path))?;
    let mut file = tokio::fs::File::from_std(file);
    let mut stream = body.into_inner();
    let mut hasher = Sha256::new();
    let mut size = 0_u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        size = size.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
        if size > max {
            return Err(multipart_error(key, MultipartErrorKind::PartTooLarge));
        }
        hasher.update(&chunk);
        file.write_all(&chunk).await.map_err(io(&path))?;
    }
    file.sync_all().await.map_err(io(&path))?;
    trace(DurabilityStep::FileSynced, &path);
    Ok((size, format!("{:x}", hasher.finalize())))
}

#[async_trait]
impl MultipartBlobStore for LocalStorageBackend {
    fn multipart_limits(&self) -> MultipartLimits {
        MultipartLimits::new(1, self.multipart_max_part_size(), 10_000)
    }

    async fn start_multipart(
        &self,
        key: &str,
        options: MultipartStartOptions,
    ) -> Result<MultipartUploadHandle, StorageError> {
        // Refuse a key the completed upload could not be written to.
        let id = Uuid::new_v4().hyphenated().to_string();
        let manifest = Manifest {
            format_version: MANIFEST_FORMAT,
            key: key.to_string(),
            content_type: options.put.content_type,
            if_not_exists: options.if_not_exists,
            started_at_unix: OffsetDateTime::now_utc().unix_timestamp(),
        };
        let bytes = serde_json::to_vec(&manifest).map_err(json_error)?;
        let owned_key = key.to_string();
        let upload_id = id.clone();
        self.blocking(move |backend| {
            backend.ensure_internal_dir();
            backend.check_write_key(&owned_key)?;
            let rel = backend.rel_for(&owned_key)?;
            check_leaf(&rel, &owned_key)?;
            if let Some(target) = backend.locate_blocking(&rel, &owned_key)? {
                target.refuse_link_leaf(&owned_key)?;
            }
            let uploads = backend.prepare_dir_blocking(&UPLOADS, &owned_key)?;
            let path = uploads.child_path(&upload_id);
            if !uploads.create_dir(&upload_id).map_err(io(&path))? {
                return Err(StorageError::io(
                    &path,
                    std::io::ErrorKind::AlreadyExists.into(),
                ));
            }
            sync_dir(&uploads)?;
            let dir = uploads
                .child_dir(&upload_id)
                .map_err(|error| fs_error(error, &owned_key, &path))?
                .ok_or_else(|| not_found(&path))?;
            write_durably(&dir, MANIFEST, &bytes)
        })
        .await?;
        Ok(MultipartUploadHandle {
            backend: StorageBackend::Local,
            key: key.to_string(),
            upload_id: id,
            if_not_exists: options.if_not_exists,
        })
    }

    async fn upload_part(
        &self,
        handle: &MultipartUploadHandle,
        part_number: u32,
        body: StorageByteStream,
    ) -> Result<PartReceipt, StorageError> {
        let id = self.upload_id(handle)?;
        check_part_number(&handle.key, part_number, self.multipart_limits())?;
        let unknown = || multipart_error(&handle.key, MultipartErrorKind::UnknownUpload);
        let key = handle.key.clone();
        let lookup_id = id.clone();
        let upload = self
            .blocking(move |backend| {
                let Some(upload) = backend.upload_blocking(&lookup_id, &key)? else {
                    return Ok(None);
                };
                let manifest = read_manifest(&upload.dir, &key)?;
                Ok(manifest
                    .filter(|manifest| manifest.key == key)
                    .map(|_| upload))
            })
            .await?
            .ok_or_else(unknown)?;

        // The data file has a unique name, so concurrent uploads of one part
        // number never write the same file; the receipt rename picks one.
        let data_file = format!("part-{part_number:05}.{}.data", Uuid::new_v4());
        let written = write_part(
            &handle.key,
            Arc::clone(&upload.dir),
            data_file.clone(),
            body,
            self.multipart_max_part_size(),
        )
        .await;
        let (size_bytes, sha256) = match written {
            Ok(written) => written,
            Err(error) => {
                let dir = Arc::clone(&upload.dir);
                let name = data_file.clone();
                // Best-effort cleanup preserves the original part error.
                let _ = tokio::task::spawn_blocking(move || dir.remove_file(&name)).await;
                return Err(error);
            }
        };
        let committer = self.multipart_committer(&id);
        let data_sync_needed = committer.ticket_after_create();
        let receipt = PartReceipt {
            part_number,
            size_bytes,
            sha256: sha256.clone(),
            provider_tag: sha256,
        };
        let stored = StoredPart {
            receipt: receipt.clone(),
            data_file,
        };
        let bytes = serde_json::to_vec(&stored).map_err(json_error)?;
        let temp_dir = Arc::clone(&upload.dir);
        let temp_key = handle.key.clone();
        let temp_receipt =
            match tokio::task::spawn_blocking(move || match write_temp_file(&temp_dir, &bytes) {
                Ok(temp) => Ok(temp),
                Err(StorageError::Io { source, .. })
                    if source.kind() == std::io::ErrorKind::NotFound =>
                {
                    if read_manifest(&temp_dir, &temp_key)?
                        .is_none_or(|manifest| manifest.key != temp_key)
                    {
                        Err(multipart_error(
                            &temp_key,
                            MultipartErrorKind::UnknownUpload,
                        ))
                    } else {
                        Err(StorageError::io(temp_dir.path(), source))
                    }
                }
                Err(error) => Err(error),
            })
            .await
            .map_err(join_error)?
            {
                Ok(temp) => temp,
                Err(error) => {
                    let dir = Arc::clone(&upload.dir);
                    let name = stored.data_file;
                    // Best-effort cleanup preserves the original receipt write error.
                    let _ = tokio::task::spawn_blocking(move || dir.remove_file(&name)).await;
                    return Err(error);
                }
            };

        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        let should_spawn = {
            let mut state = committer
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.pending.push_back(PendingPartCommit {
                key: handle.key.clone(),
                part_number,
                data_file: stored.data_file,
                temp_receipt,
                data_sync_needed,
                reply: reply_tx,
            });
            if state.leader_active {
                false
            } else {
                state.leader_active = true;
                true
            }
        };
        if should_spawn {
            let batcher = Arc::clone(&committer);
            let uploads = Arc::clone(&upload.uploads);
            let dir = Arc::clone(&upload.dir);
            let lock = lock_name(&id);
            tokio::task::spawn_blocking(move || {
                run_commit_batches(batcher, uploads, dir, lock);
            });
        }
        reply_rx.await.map_err(|_| StorageError::Provider {
            backend: StorageBackend::Local.as_str().to_string(),
            message: "local multipart receipt commit task ended unexpectedly".to_string(),
            retryable: false,
        })??;
        Ok(receipt)
    }

    async fn list_parts(
        &self,
        handle: &MultipartUploadHandle,
    ) -> Result<Vec<PartReceipt>, StorageError> {
        let id = self.upload_id(handle)?;
        let key = handle.key.clone();
        self.blocking(move |backend| {
            let unknown = || multipart_error(&key, MultipartErrorKind::UnknownUpload);
            let upload = backend.upload_blocking(&id, &key)?.ok_or_else(unknown)?;
            if read_manifest(&upload.dir, &key)?.is_none_or(|manifest| manifest.key != key) {
                return Err(unknown());
            }
            Ok(read_stored_parts(&upload.dir, &key)?
                .into_iter()
                .map(|part| part.receipt)
                .collect())
        })
        .await
    }

    async fn complete_multipart(
        &self,
        handle: &MultipartUploadHandle,
        parts: &[PartReceipt],
    ) -> Result<MultipartCompleteOutcome, StorageError> {
        let id = self.upload_id(handle)?;
        // Completion publishes the object, so the key policy applies here as
        // it does to every other write: an upload started before canonical
        // keys were enabled cannot publish a key they refuse.
        self.check_write_key(&handle.key)?;
        let key = handle.key.clone();
        let parts = parts.to_vec();
        let limits = self.multipart_limits();
        let handle_condition = handle.if_not_exists;
        let lookup_key = key.clone();
        let (uploads, rel) = self
            .blocking(move |backend| {
                // Refuse a temporary-shaped key before taking the lock or
                // creating any directory.
                let rel = backend.rel_for(&lookup_key)?;
                check_leaf(&rel, &lookup_key)?;
                let uploads = backend.uploads_blocking(&lookup_key)?.ok_or_else(|| {
                    multipart_error(&lookup_key, MultipartErrorKind::UnknownUpload)
                })?;
                Ok((uploads, rel))
            })
            .await?;
        let backend = self.clone();
        let held = Arc::clone(&uploads);
        let upload_id = id.clone();
        let outcome = locked(
            Arc::clone(&uploads),
            lock_name(&id),
            key.clone(),
            move || {
                let unknown = || multipart_error(&key, MultipartErrorKind::UnknownUpload);
                let dir = held
                    .child_dir(&upload_id)
                    .map_err(|error| fs_error(error, &key, &held.child_path(&upload_id)))?
                    .ok_or_else(unknown)?;
                let manifest = read_manifest(&dir, &key)?
                    .filter(|manifest| manifest.key == key)
                    .ok_or_else(unknown)?;
                let stored = read_stored_parts(&dir, &key)?;
                let receipts = stored
                    .iter()
                    .map(|part| part.receipt.clone())
                    .collect::<Vec<_>>();
                verify_receipts(&key, &receipts, &parts, limits)?;

                let target = backend.prepare_blocking(&rel, &key)?;
                let target_path = target.path();
                let temp = temp_file_name();
                let temp_path = target.dir.child_path(&temp);
                let assembled = (|| {
                    let mut output = target.dir.create_new(&temp).map_err(io(&temp_path))?;
                    let total_expected_bytes: u64 =
                        stored.iter().map(|part| part.receipt.size_bytes).sum();
                    let buffer_len = usize::try_from(total_expected_bytes)
                        .unwrap_or(1024 * 1024)
                        .clamp(8 * 1024, 1024 * 1024);
                    let mut buffer = vec![0_u8; buffer_len];
                    let (size_bytes, sha256_hex) = if let [part] = stored.as_slice() {
                        // A single-part upload's part digest is the object
                        // digest, so one SHA-256 pass both verifies the staged
                        // file and produces the completion outcome.
                        let path = dir.child_path(&part.data_file);
                        let mut input = open_existing(&dir, &part.data_file, &key)?;
                        let mut part_size = 0_u64;
                        let mut hasher = Sha256::new();
                        loop {
                            let read = input.read(&mut buffer).map_err(io(&path))?;
                            if read == 0 {
                                break;
                            }
                            hasher.update(&buffer[..read]);
                            output.write_all(&buffer[..read]).map_err(io(&temp_path))?;
                            part_size += read as u64;
                        }
                        let digest = format!("{:x}", hasher.finalize());
                        if part_size != part.receipt.size_bytes || digest != part.receipt.sha256 {
                            return Err(multipart_error(&key, MultipartErrorKind::ReceiptMismatch));
                        }
                        (part_size, digest)
                    } else {
                        let mut hasher = Sha256::new();
                        let mut size_bytes = 0_u64;
                        for part in &stored {
                            let path = dir.child_path(&part.data_file);
                            // Part data is opened like any other read: never through
                            // a link, and never a file another hard link shares.
                            let mut input = open_existing(&dir, &part.data_file, &key)?;
                            let mut part_size = 0_u64;
                            let mut part_hasher = Sha256::new();
                            loop {
                                let read = input.read(&mut buffer).map_err(io(&path))?;
                                if read == 0 {
                                    break;
                                }
                                part_hasher.update(&buffer[..read]);
                                hasher.update(&buffer[..read]);
                                output.write_all(&buffer[..read]).map_err(io(&temp_path))?;
                                part_size += read as u64;
                            }
                            // A part file changed on disk after its receipt was written.
                            if part_size != part.receipt.size_bytes
                                || format!("{:x}", part_hasher.finalize()) != part.receipt.sha256
                            {
                                return Err(multipart_error(
                                    &key,
                                    MultipartErrorKind::ReceiptMismatch,
                                ));
                            }
                            size_bytes += part_size;
                        }
                        (size_bytes, format!("{:x}", hasher.finalize()))
                    };
                    output.sync_all().map_err(io(&temp_path))?;
                    trace(DurabilityStep::FileSynced, &temp_path);
                    Ok(BlobWriteOutcome {
                        size_bytes,
                        sha256_hex,
                    })
                })();
                let outcome = match assembled {
                    Ok(outcome) => outcome,
                    Err(error) => {
                        // Best-effort cleanup preserves the assembly error.
                        let _ = target.dir.remove_file(&temp);
                        return Err(error);
                    }
                };

                let published = if let Err(error) = target.refuse_link_leaf(&key) {
                    Err(error)
                } else if manifest.if_not_exists || handle_condition {
                    match target.dir.rename_noreplace(&temp, &target.leaf) {
                        Ok(()) => Ok(()),
                        // A completion that crashed after publishing left these
                        // staged parts behind. Its retry finds its own object: that
                        // is success, recognised by an identical size and digest.
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                            if file_digest(&target.dir, &target.leaf, &key)?
                                == (outcome.size_bytes, outcome.sha256_hex.clone())
                            {
                                Ok(())
                            } else {
                                Err(StorageError::PreconditionFailed {
                                    key: key.clone(),
                                    condition: "object already exists".to_string(),
                                })
                            }
                        }
                        Err(source) => Err(crate::local::publish_error(&target_path, source)),
                    }
                } else {
                    target
                        .dir
                        .rename(&temp, &target.leaf)
                        .map_err(io(&target_path))
                };
                // Gone after a rename; left behind after a refused create.
                // Best-effort unlink preserves the publication result.
                let _ = target.dir.remove_file(&temp);
                published?;
                trace_published(Some(&temp_path), &target_path);
                sync_dir(&target.dir).map_err(StorageError::single_attempt)?;

                // The object is published; the staged parts are no longer needed.
                drop(dir);
                held.remove_tree(&upload_id)
                    .map_err(io(&held.child_path(&upload_id)))?;
                Ok(outcome)
            },
        )
        .await?;
        let lock = lock_name(&id);
        self.forget_multipart_committer(&id);
        // The upload is gone and its leftover lock can be cleaned up later.
        let _ = tokio::task::spawn_blocking(move || uploads.remove_file(&lock)).await;
        Ok(MultipartCompleteOutcome {
            size_bytes: outcome.size_bytes,
            sha256_hex: Some(outcome.sha256_hex),
        })
    }

    async fn abort_multipart(&self, handle: &MultipartUploadHandle) -> Result<(), StorageError> {
        let id = match self.upload_id(handle) {
            Ok(id) => id,
            // An identifier this backend never issued names no upload.
            Err(StorageError::Multipart {
                kind: MultipartErrorKind::UnknownUpload,
                ..
            }) => return Ok(()),
            Err(error) => return Err(error),
        };
        let key = handle.key.clone();
        let lookup = (id.clone(), key.clone());
        let found = self
            .blocking(move |backend| {
                let Some(uploads) = backend.uploads_blocking(&lookup.1)? else {
                    return Ok(None);
                };
                let Some(dir) = uploads
                    .child_dir(&lookup.0)
                    .map_err(|error| fs_error(error, &lookup.1, &uploads.child_path(&lookup.0)))?
                else {
                    if uploads
                        .info(&lookup.0)
                        .map_err(io(&uploads.child_path(&lookup.0)))?
                        .is_none()
                    {
                        // The upload is gone and its leftover lock can be cleaned up later.
                        let _ = uploads.remove_file(&lock_name(&lookup.0));
                    }
                    return Ok(None);
                };
                if read_manifest(&dir, &lookup.1)?.is_none_or(|manifest| manifest.key != lookup.1) {
                    return Ok(None);
                }
                Ok(Some(uploads))
            })
            .await?;
        let Some(uploads) = found else {
            return Ok(());
        };
        let held = Arc::clone(&uploads);
        let upload_id = id.clone();
        let abort_key = key.clone();
        let removed = locked(Arc::clone(&uploads), lock_name(&id), key, move || {
            let Some(dir) = held
                .child_dir(&upload_id)
                .map_err(|error| fs_error(error, &abort_key, &held.child_path(&upload_id)))?
            else {
                return Ok(false);
            };
            if read_manifest(&dir, &abort_key)?.is_none_or(|manifest| manifest.key != abort_key) {
                return Ok(false);
            }
            drop(dir);
            held.remove_tree(&upload_id)
                .map_err(io(&held.child_path(&upload_id)))?;
            Ok(true)
        })
        .await?;
        if removed {
            let lock = lock_name(&id);
            self.forget_multipart_committer(&id);
            // The upload is gone and its leftover lock can be cleaned up later.
            let _ = tokio::task::spawn_blocking(move || uploads.remove_file(&lock)).await;
        }
        Ok(())
    }

    async fn list_incomplete_multipart(
        &self,
        prefix: &str,
        continuation: Option<String>,
        limit: usize,
    ) -> Result<IncompleteMultipartPage, StorageError> {
        crate::blob::validate_blob_prefix(prefix)?;
        let prefix = prefix.to_string();
        let (mut found, after) = self
            .blocking(move |backend| {
                backend.check_root_name(&prefix)?;
                let after = continuation
                    .map(|token| {
                        serde_json::from_str::<(String, String)>(&token).map_err(|_| {
                            StorageError::PreconditionFailed {
                                key: prefix.to_string(),
                                condition: "invalid multipart listing continuation".to_string(),
                            }
                        })
                    })
                    .transpose()?;
                let mut found = Vec::new();
                let Some(uploads) = backend.uploads_blocking(&prefix)? else {
                    return Ok((found, after));
                };
                let entries = uploads
                    .entries()
                    .map_err(|source| StorageError::io(uploads.path(), source))?;
                for entry in entries {
                    if entry.kind != Kind::Dir {
                        continue;
                    }
                    let Some(id) = entry
                        .name
                        .to_str()
                        .filter(|name| Uuid::parse_str(name).is_ok() && !name.ends_with(".lock"))
                        .map(str::to_string)
                    else {
                        continue;
                    };
                    let dir = match uploads.child_dir(&id) {
                        Ok(Some(dir)) => dir,
                        Ok(None) => continue,
                        // Replaced by a link: not an upload this backend made.
                        Err(err) if crate::local_fs::is_refusal(&err) => continue,
                        Err(source) => {
                            return Err(StorageError::io(uploads.child_path(&id), source));
                        }
                    };
                    // A directory without a manifest is a start that never
                    // finished; a manifest that is a link is not this
                    // backend's.
                    let manifest = match read_manifest(&dir, &id) {
                        Ok(Some(manifest)) => manifest,
                        Ok(None) | Err(StorageError::InvalidStorageKey { .. }) => continue,
                        Err(error) => return Err(error),
                    };
                    if manifest.key.starts_with(&prefix) && validate_blob_key(&manifest.key).is_ok()
                    {
                        found.push((
                            manifest.key,
                            id,
                            manifest.started_at_unix,
                            manifest.if_not_exists,
                        ));
                    }
                }
                Ok((found, after))
            })
            .await?;
        found.sort();
        let mut page = IncompleteMultipartPage::default();
        let mut remaining = found
            .into_iter()
            .filter(|(key, id, _, _)| {
                after
                    .as_ref()
                    .is_none_or(|(after_key, after_id)| (key, id) > (after_key, after_id))
            })
            .peekable();
        while let Some((key, id, started, if_not_exists)) = remaining.next() {
            if page.uploads.len() == limit.max(1) {
                break;
            }
            let more = remaining.peek().is_some();
            page.uploads.push(IncompleteMultipartUpload {
                handle: MultipartUploadHandle {
                    backend: StorageBackend::Local,
                    key: key.clone(),
                    upload_id: id.clone(),
                    if_not_exists,
                },
                // An unrepresentable initiation time is reported as unknown.
                started_at: OffsetDateTime::from_unix_timestamp(started).ok(),
            });
            if page.uploads.len() == limit.max(1) && more {
                page.next_continuation =
                    Some(serde_json::to_string(&(key, id)).expect("a string pair serializes"));
            }
        }
        Ok(page)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn stored_part_deserialization_validates_data_file_pattern() {
        let id = Uuid::new_v4().hyphenated().to_string();
        let valid = serde_json::json!({
            "receipt": {
                "part_number": 1,
                "size_bytes": 4,
                "sha256": "0".repeat(64),
                "provider_tag": "0".repeat(64),
            },
            "data_file": format!("part-00001.{id}.data"),
        });
        assert!(serde_json::from_value::<StoredPart>(valid).is_ok());

        for bad in [
            "/etc/passwd".to_string(),
            "../secret.txt".to_string(),
            format!("sub/part-00001.{id}.data"),
            format!("part-00001.{id}.data\0"),
            format!("part-00002.{id}.data"),
            format!("part-00001.{}.data", id.to_uppercase()),
            "part-00001.not-a-uuid.data".to_string(),
        ] {
            let invalid = serde_json::json!({
                "receipt": {
                    "part_number": 1,
                    "size_bytes": 4,
                    "sha256": "0".repeat(64),
                    "provider_tag": "0".repeat(64),
                },
                "data_file": bad,
            });
            assert!(
                serde_json::from_value::<StoredPart>(invalid).is_err(),
                "must reject invalid data_file {bad:?}"
            );
        }
    }

    #[tokio::test]
    async fn complete_multipart_refuses_symlink_planted_during_assembly() {
        let outside = tempfile::tempdir().unwrap();
        let outside_target = outside.path().join("target.bin");
        std::fs::write(&outside_target, b"keep-outside").unwrap();

        let root = tempfile::tempdir().unwrap();
        let store = LocalStorageBackend::new(root.path());
        let handle = store
            .start_multipart("raced/leaf.bin", MultipartStartOptions::default())
            .await
            .unwrap();
        let receipt = store
            .upload_part(
                &handle,
                1,
                StorageByteStream::from_bytes(&b"multipart payload"[..]),
            )
            .await
            .unwrap();

        let link_path = root.path().join("raced/leaf.bin");
        let target_clone = outside_target.clone();
        let link_clone = link_path.clone();
        // Fires right after `prepare_blocking` (before assembly finishes and
        // before `rename` / `rename_noreplace`), testing the post-assembly
        // `refuse_link_leaf` guard.
        crate::local::race_hook::set(root.path(), move || {
            std::os::unix::fs::symlink(&target_clone, &link_clone).unwrap();
        });

        let err = store
            .complete_multipart(&handle, &[receipt])
            .await
            .unwrap_err();
        assert!(
            matches!(err, StorageError::InvalidStorageKey { .. }),
            "symlink planted before rename must be refused: {err:?}"
        );
        assert!(
            std::fs::symlink_metadata(&link_path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read(&outside_target).unwrap(), b"keep-outside");
    }
}
