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
    io::{Read, Write},
    path::Path,
    sync::Arc,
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
/// Largest local part by default; only S3 imposes a minimum part size.
pub(crate) const DEFAULT_MAX_PART_SIZE: u64 = 5 * 1024 * 1024 * 1024;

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

/// Write `bytes` to `name` in `dir` through a fsynced temporary file and an
/// atomic rename.
fn write_durably(dir: &Dir, name: &str, bytes: &[u8]) -> Result<(), StorageError> {
    let temp = format!(".{}.tmp", Uuid::new_v4());
    let temp_path = dir.child_path(&temp);
    let path = dir.child_path(name);
    let result = (|| {
        let mut file = dir.create_new(&temp).map_err(io(&temp_path))?;
        file.write_all(bytes).map_err(io(&temp_path))?;
        file.sync_all().map_err(io(&temp_path))?;
        dir.rename(&temp, name).map_err(io(&path))?;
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
        let key = handle.key.clone();
        let dir = Arc::clone(&upload.dir);
        locked(upload.uploads, lock_name(&id), key.clone(), move || {
            if read_manifest(&dir, &key)?.is_none_or(|manifest| manifest.key != key) {
                // Best-effort cleanup preserves the original part error.
                let _ = dir.remove_file(&stored.data_file);
                return Err(multipart_error(&key, MultipartErrorKind::UnknownUpload));
            }
            let receipt_name = part_receipt_name(part_number);
            // The previous receipt is only needed to reclaim superseded data.
            // Keep allowing a replacement even if that receipt is damaged.
            let previous = read_file(&dir, &receipt_name, &key)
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
            sync_dir(&dir)?;
            let bytes = serde_json::to_vec(&stored).map_err(json_error)?;
            write_durably(&dir, &receipt_name, &bytes)?;
            if let Some(previous) = previous
                && previous.receipt.part_number == part_number
                && is_valid_part_data_file(&previous.data_file, part_number)
                && previous.data_file != stored.data_file
            {
                // The replacement receipt is committed, so old part cleanup is best effort.
                let _ = dir.remove_file(&previous.data_file);
            }
            Ok(())
        })
        .await?;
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
                    let mut hasher = Sha256::new();
                    let mut size_bytes = 0_u64;
                    let mut buffer = vec![0_u8; 1024 * 1024];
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
                            return Err(multipart_error(&key, MultipartErrorKind::ReceiptMismatch));
                        }
                        size_bytes += part_size;
                    }
                    output.sync_all().map_err(io(&temp_path))?;
                    trace(DurabilityStep::FileSynced, &temp_path);
                    Ok(BlobWriteOutcome {
                        size_bytes,
                        sha256_hex: format!("{:x}", hasher.finalize()),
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
