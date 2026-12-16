use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, SeekFrom};
use tokio_util::io::ReaderStream;

use crate::{
    BlobBody, BlobListPage, BlobMetadata, BlobPutOptions, BlobStore, BlobWriteOutcome,
    BoxedMultipartWriter, MultipartWriter, ObjectContentRange, ObjectInfo, ObjectMetadata,
    ObjectRangeBody, ObjectStorage, StorageBackend, StorageByteStream, StorageError,
    StorageObjectBody, StoredObject, StreamingObjectStore, collect_storage_stream,
    key::{is_temp_file_name, temp_file_name},
    local_fs::{self, Dir, Kind},
    validate_blob_key, validate_object_bucket,
};

/// Internal staging and metadata directory at the root. Caller keys cannot
/// address it: [`validate_blob_key`] reserves its name, and
/// [`LocalStorageBackend`] refuses any other name that resolves to it.
pub(crate) const INTERNAL_STORAGE_DIR: &str = crate::blob::INTERNAL_NAMESPACE;
const OBJECT_METADATA_DIR: &str = "object-metadata";
const READ_BUFFER_SIZE: usize = 64 * 1024;
/// Most directories a backend remembers as durable before it forgets them all.
const MAX_DURABLE_DIRS: usize = 4_096;

/// Local filesystem object storage backend.
///
/// The root tree must be managed by the trusted storage deployment, and
/// filesystem permissions should keep untrusted local actors from writing to
/// it.
///
/// On Unix, operations resolve through held directory handles and refuse
/// symbolic links below the root and reads of files with multiple hard links.
/// The configured root itself may be a link.
///
/// On Windows, hosts must explicitly use [`Self::new_trusted_windows_root`].
/// Its path-based access relies on the host to prevent concurrent changes
/// to the root, its ancestors, and its descendants.
#[derive(Clone, Debug)]
pub struct LocalStorageBackend {
    root: PathBuf,
    multipart_max_part_size: u64,
    /// Whether new writes must use canonical keys; see
    /// [`Self::with_canonical_keys`].
    canonical_keys: bool,
    /// Directories below the root whose entries, and every ancestor's entry up
    /// to the root, this backend (or a clone) has synced.
    durable_dirs: Arc<Mutex<HashSet<PathBuf>>>,
    /// Per-upload multipart receipt commit batchers, shared across clones.
    multipart_committers:
        Arc<Mutex<HashMap<String, Arc<crate::local_multipart::UploadCommitBatcher>>>>,
}

impl LocalStorageBackend {
    /// Creates a local storage backend rooted at the given directory.
    ///
    /// Not available on Windows, where path operations cannot promise the
    /// link boundary this constructor stands for; use
    /// [`Self::new_trusted_windows_root`] there.
    #[cfg(not(windows))]
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self::from_root(root.into())
    }

    /// Constructs storage for a host-controlled Windows root.
    ///
    /// The host must prevent other processes from changing the root, its
    /// ancestors and descendants while storage runs. Windows path operations
    /// do not enforce a race-safe link boundary. Prefer Unix or native SMB
    /// storage when this trust requirement cannot be met.
    ///
    /// The plain constructor `new` does not exist on Windows so that a host
    /// cannot obtain a backend by accident: a call that would silently
    /// promise the Unix link boundary fails to compile there, and the host
    /// must name this trusted-root constructor and accept its requirement.
    ///
    /// On Unix this is equivalent to `new`; the link boundary remains
    /// enforced. The method is available there to support portable hosts.
    #[must_use]
    pub fn new_trusted_windows_root(root: impl Into<PathBuf>) -> Self {
        Self::from_root(root.into())
    }

    fn from_root(root: PathBuf) -> Self {
        Self {
            root,
            multipart_max_part_size: crate::local_multipart::DEFAULT_MAX_PART_SIZE,
            canonical_keys: false,
            durable_dirs: Arc::default(),
            multipart_committers: Arc::default(),
        }
    }

    pub(crate) fn multipart_committer(
        &self,
        upload_id: &str,
    ) -> Arc<crate::local_multipart::UploadCommitBatcher> {
        let mut committers = self
            .multipart_committers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = committers.get(upload_id) {
            return Arc::clone(existing);
        }
        if committers.len() >= MAX_DURABLE_DIRS {
            committers.retain(|_, committer| committer.is_active());
        }
        let committer = Arc::new(crate::local_multipart::UploadCommitBatcher::default());
        committers.insert(upload_id.to_string(), Arc::clone(&committer));
        committer
    }

    pub(crate) fn forget_multipart_committer(&self, upload_id: &str) {
        let mut committers = self
            .multipart_committers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        committers.remove(upload_id);
    }

    /// Refuses new writes whose key [`validate_canonical_blob_key`] refuses;
    /// off by default.
    ///
    /// Enable it for a root on a case-insensitive or normalising file system,
    /// such as NTFS, APFS or an OS-mounted SMB share, where two keys that
    /// differ only in case or Unicode normalisation would name the same file.
    /// Canonical keys are lowercase ASCII and portable, so no two distinct
    /// canonical keys can alias. It applies to the keys of new writes and
    /// every publication: [`BlobStore::put_blob`],
    /// [`BlobStore::put_blob_if_not_exists`], the destination of
    /// [`BlobStore::copy_blob`], multipart starts and completions, including
    /// completion of an upload started before the mode was enabled, and the
    /// `bucket/key` of streaming objects. A refused write fails with
    /// [`StorageError::InvalidStorageKey`] before any filesystem change.
    /// Reads, deletes and listings keep the ordinary validation, so objects
    /// written before the mode was enabled stay readable, listed and
    /// deletable.
    ///
    /// [`validate_canonical_blob_key`]: crate::validate_canonical_blob_key
    #[must_use]
    pub fn with_canonical_keys(mut self, enabled: bool) -> Self {
        self.canonical_keys = enabled;
        self
    }

    /// Applies [`Self::with_canonical_keys`] to the key of a new write.
    pub(crate) fn check_write_key(&self, key: &str) -> Result<(), StorageError> {
        if self.canonical_keys {
            crate::validate_canonical_blob_key(key)?;
        }
        Ok(())
    }

    /// Sets the largest accepted multipart part, at most 5 GiB (the default).
    #[must_use]
    pub fn with_multipart_max_part_size(mut self, bytes: u64) -> Self {
        self.multipart_max_part_size =
            bytes.clamp(1, crate::local_multipart::DEFAULT_MAX_PART_SIZE);
        self
    }

    pub(crate) fn multipart_max_part_size(&self) -> u64 {
        self.multipart_max_part_size
    }

    /// Removes stale temporary upload files under the local storage root.
    ///
    /// Only files named exactly `.<uuid>.uploading`, the form this backend
    /// writes, are considered temporary; a file whose name merely ends with
    /// `.uploading` is a stored object and is never removed. Temporary files
    /// left by versions before 0.9.1, named `<name>.<uuid>.uploading`, cannot
    /// be told apart from stored objects and are not removed either; see the
    /// migration guide. Callers should schedule this periodically if the process
    /// may be interrupted during writes. The sweep walks the tree relative to
    /// held directory handles and never follows a link: symbolic links
    /// (including directory links and cycles) and other non-file entries are
    /// skipped, and a root that is itself a symbolic link is not swept.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError`] when the storage root cannot be walked or a
    /// stale temp file cannot be removed.
    pub async fn sweep_temp_files(&self, older_than: Duration) -> Result<usize, StorageError> {
        let now = SystemTime::now();
        self.blocking(move |backend| {
            let root = match Dir::open_root_nofollow(&backend.root) {
                Ok(Some(root)) => root,
                Ok(None) => return Ok(0),
                Err(err) if local_fs::is_refusal(&err) => return Ok(0),
                Err(source) => return Err(StorageError::io(&backend.root, source)),
            };
            let mut removed = 0;
            let mut stack = vec![root];
            while let Some(dir) = stack.pop() {
                let entries = match dir.entries() {
                    Ok(entries) => entries,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(source) => return Err(StorageError::io(dir.path(), source)),
                };
                for entry in entries {
                    let Some(name) = entry.name.to_str() else {
                        continue;
                    };
                    match entry.kind {
                        Kind::File if is_temp_file_name(name) => {
                            let path = dir.child_path(name);
                            let info = match dir.info(name) {
                                Ok(Some(info)) => info,
                                Ok(None) => continue,
                                Err(source) => return Err(StorageError::io(&path, source)),
                            };
                            if info.kind == Kind::File
                                && is_older_than(info.modified, now, older_than)
                            {
                                match dir.remove_file(name) {
                                    Ok(()) => removed += 1,
                                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                                    Err(source) => return Err(StorageError::io(&path, source)),
                                }
                            }
                        }
                        Kind::Dir => match dir.child_dir(name) {
                            Ok(Some(child)) => stack.push(child),
                            Ok(None) => {}
                            // Replaced by a link since it was listed.
                            Err(err) if local_fs::is_refusal(&err) => {}
                            Err(source) => {
                                return Err(StorageError::io(dir.child_path(name), source));
                            }
                        },
                        _ => {}
                    }
                }
            }
            Ok(removed)
        })
        .await
    }

    /// The root-relative path of a caller's key. Call on the blocking pool.
    pub(crate) fn rel_for(&self, key: &str) -> Result<String, StorageError> {
        validate_blob_key(key)?;
        self.check_root_name(key)?;
        Ok(key.to_string())
    }

    fn object_rel_for(&self, bucket: &str, key: &str) -> Result<String, StorageError> {
        validate_object_bucket(bucket)?;
        validate_blob_key(key)?;
        self.check_root_name(bucket)?;
        refuse_colon(key)?;
        Ok(format!("{bucket}/{key}"))
    }

    fn object_metadata_rel_for(&self, bucket: &str, key: &str) -> Result<String, StorageError> {
        validate_object_bucket(bucket)?;
        validate_blob_key(key)?;
        self.check_root_name(bucket)?;
        refuse_colon(key)?;
        Ok(format!(
            "{INTERNAL_STORAGE_DIR}/{OBJECT_METADATA_DIR}/{bucket}/{key}.metadata.json"
        ))
    }
}

impl LocalStorageBackend {
    /// Creates the internal directory if it is missing. Writes call this before
    /// they check names, so a name that a case-insensitive or aliasing
    /// filesystem resolves to the internal directory can never claim it first:
    /// it resolves to the existing directory and [`Self::check_root_name`]
    /// refuses it. Best effort; a write that cannot create it fails on its own.
    /// Call on the blocking pool.
    pub(crate) fn ensure_internal_dir(&self) {
        #[cfg(test)]
        async_poll_guard::assert_off_async_worker("ensure_internal_dir");
        if let Err(error) = std::fs::create_dir_all(&self.root) {
            tracing::warn!(kind = ?error.kind(), "local storage root setup failed");
            return;
        }
        match Dir::open_root(&self.root) {
            Ok(Some(root)) => {
                if let Err(error) = root.create_dir(INTERNAL_STORAGE_DIR) {
                    tracing::warn!(kind = ?error.kind(), "local storage internal directory setup failed");
                }
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(kind = ?error.kind(), "local storage root could not be opened during setup");
            }
        }
    }

    /// Compares opened directory handles, never reopening either by path.
    fn aliases_internal_dir(&self, name: &str) -> bool {
        #[cfg(test)]
        async_poll_guard::assert_off_async_worker("aliases_internal_dir");
        let Ok(Some(root)) = Dir::open_root(&self.root) else {
            return false;
        };
        // A no-follow refusal is itself an invalid caller name, including
        // when listing would otherwise skip the link and return an empty page.
        root.same_child_directory(name, INTERNAL_STORAGE_DIR)
            .unwrap_or_else(|error| local_fs::is_refusal(&error))
    }

    /// Local checks for a caller's root-relative key, listing prefix or bucket,
    /// after the shared lexical validation: on Windows no component contains
    /// `:`, which names an alternate data stream there, and the first
    /// component does not resolve to the internal directory. Call on the
    /// blocking pool.
    pub(crate) fn check_root_name(&self, name: &str) -> Result<(), StorageError> {
        refuse_colon(name)?;
        let first = name.split('/').next().unwrap_or_default();
        if !first.is_empty() && self.aliases_internal_dir(first) {
            return Err(StorageError::InvalidStorageKey {
                key: name.to_string(),
            });
        }
        Ok(())
    }
}

/// On Windows, refuses a local key or prefix containing `:`, which separates
/// an alternate data stream (`name::$INDEX_ALLOCATION` aliases a directory).
/// Elsewhere `:` is an ordinary filename character.
fn refuse_colon(name: &str) -> Result<(), StorageError> {
    if cfg!(windows) && name.contains(':') {
        return Err(StorageError::InvalidStorageKey {
            key: name.to_string(),
        });
    }
    Ok(())
}

/// The directory components and the leaf name of a root-relative path.
pub(crate) fn split_rel(rel: &str) -> (Vec<&str>, &str) {
    match rel.rsplit_once('/') {
        Some((dirs, leaf)) => (dirs.split('/').collect(), leaf),
        None => (Vec::new(), rel),
    }
}

/// Refuses a key whose leaf is itself a temporary name, so that listing and
/// [`LocalStorageBackend::sweep_temp_files`] never mistake a caller's object
/// for an interrupted upload.
pub(crate) fn check_leaf(rel: &str, key: &str) -> Result<(), StorageError> {
    if is_temp_file_name(split_rel(rel).1) {
        return Err(StorageError::InvalidStorageKey {
            key: key.to_string(),
        });
    }
    Ok(())
}

/// Maps a filesystem error for `key`: a refused link or hard link becomes
/// [`StorageError::InvalidStorageKey`], anything else an I/O error at `path`.
pub(crate) fn fs_error(error: std::io::Error, key: &str, path: &Path) -> StorageError {
    if local_fs::is_refusal(&error) {
        StorageError::InvalidStorageKey {
            key: key.to_string(),
        }
    } else {
        StorageError::io(path, error)
    }
}

/// An I/O failure of a no-replace publication. When the entry may remain
/// published although the call failed (a failed rollback), a retry would find
/// its own key taken, so the failure is reported as a non-retryable,
/// outcome-unknown error, like a failed directory sync after publication.
pub(crate) fn publish_error(path: &Path, source: std::io::Error) -> StorageError {
    let unknown = local_fs::is_outcome_unknown(&source);
    let error = StorageError::io(path, source);
    if unknown {
        StorageError::single_attempt(error)
    } else {
        error
    }
}

/// A key's parent directory, held open, and the key's leaf name in it.
pub(crate) struct Located {
    pub(crate) dir: Arc<Dir>,
    pub(crate) leaf: String,
}

impl Located {
    pub(crate) fn path(&self) -> PathBuf {
        self.dir.child_path(&self.leaf)
    }

    /// Refuses when the leaf is a link. Replacing or removing a link would
    /// not follow it, but a key that names a link is refused everywhere.
    pub(crate) fn refuse_link_leaf(&self, key: &str) -> Result<(), StorageError> {
        match self.dir.info(&self.leaf) {
            Ok(Some(info)) if info.kind == Kind::Link => Err(StorageError::InvalidStorageKey {
                key: key.to_string(),
            }),
            Ok(_) => Ok(()),
            Err(error) => Err(fs_error(error, key, &self.path())),
        }
    }

    /// Opens the leaf for reading without following a link, with its
    /// metadata, or `None` when it does not exist.
    pub(crate) fn open_read(
        &self,
        key: &str,
    ) -> Result<Option<(std::fs::File, std::fs::Metadata)>, StorageError> {
        let Some(file) = self
            .dir
            .open_read(&self.leaf)
            .map_err(|error| fs_error(error, key, &self.path()))?
        else {
            return Ok(None);
        };
        let metadata = file
            .metadata()
            .map_err(|source| StorageError::io(self.path(), source))?;
        Ok(Some((file, metadata)))
    }
}

impl LocalStorageBackend {
    /// Runs `operation` on the blocking pool with a clone of this backend.
    pub(crate) async fn blocking<T: Send + 'static>(
        &self,
        operation: impl FnOnce(Self) -> Result<T, StorageError> + Send + 'static,
    ) -> Result<T, StorageError> {
        let backend = self.clone();
        tokio::task::spawn_blocking(move || operation(backend))
            .await
            .map_err(crate::local_multipart::join_error)?
    }

    /// Opens the root, or `None` when it does not exist.
    pub(crate) fn open_root(&self) -> Result<Option<Dir>, StorageError> {
        #[cfg(test)]
        async_poll_guard::assert_off_async_worker("open_root");
        Dir::open_root(&self.root).map_err(|source| StorageError::io(&self.root, source))
    }

    /// Opens the directory `components` below the root without creating
    /// anything, or `None` when it does not exist.
    pub(crate) fn open_dir_blocking(
        &self,
        components: &[&str],
        key: &str,
    ) -> Result<Option<Dir>, StorageError> {
        let Some(root) = self.open_root()? else {
            return Ok(None);
        };
        let path = components
            .iter()
            .fold(self.root.clone(), |path, name| path.join(name));
        root.descend(components)
            .map_err(|error| fs_error(error, key, &path))
    }

    /// Finds the directory holding `rel` without creating anything, or
    /// `None` when it does not exist.
    pub(crate) fn locate_blocking(
        &self,
        rel: &str,
        key: &str,
    ) -> Result<Option<Located>, StorageError> {
        #[cfg(test)]
        async_poll_guard::assert_off_async_worker("locate_blocking");
        let (dirs, leaf) = split_rel(rel);
        let located = self.open_dir_blocking(&dirs, key)?.map(|dir| Located {
            dir: Arc::new(dir),
            leaf: leaf.to_string(),
        });
        #[cfg(test)]
        race_hook::fire(&self.root);
        Ok(located)
    }

    /// Creates the directory holding `rel` durably (see
    /// [`Self::prepare_dir_blocking`]) and refuses a leaf that is a link.
    pub(crate) fn prepare_blocking(&self, rel: &str, key: &str) -> Result<Located, StorageError> {
        #[cfg(test)]
        async_poll_guard::assert_off_async_worker("prepare_blocking");
        let (dirs, leaf) = split_rel(rel);
        let located = Located {
            dir: self.prepare_dir_blocking(&dirs, key)?,
            leaf: leaf.to_string(),
        };
        located.refuse_link_leaf(key)?;
        #[cfg(test)]
        race_hook::fire(&self.root);
        Ok(located)
    }

    /// Sets up the internal namespace, validates the caller's write key,
    /// and creates its parent on the blocking pool.
    async fn prepare_blob_write(&self, key: &str) -> Result<Located, StorageError> {
        let key = key.to_string();
        self.blocking(move |backend| {
            backend.ensure_internal_dir();
            backend.check_write_key(&key)?;
            let rel = backend.rel_for(&key)?;
            check_leaf(&rel, &key)?;
            backend.prepare_blocking(&rel, &key)
        })
        .await
    }

    /// Opens a caller's key for reading without following a link.
    fn open_key_blocking(
        &self,
        rel: &str,
        key: &str,
    ) -> Result<Option<(std::fs::File, std::fs::Metadata, PathBuf)>, StorageError> {
        let Some(located) = self.locate_blocking(rel, key)? else {
            return Ok(None);
        };
        let path = located.path();
        Ok(located
            .open_read(key)?
            .map(|(file, metadata)| (file, metadata, path)))
    }

    /// Resolves and opens the caller's key on the blocking pool.
    async fn open_key(
        &self,
        key: &str,
        resolve: impl FnOnce(&Self, &str) -> Result<String, StorageError> + Send + 'static,
    ) -> Result<Option<(tokio::fs::File, std::fs::Metadata, PathBuf)>, StorageError> {
        let key = key.to_string();
        let opened = self
            .blocking(move |backend| {
                let rel = resolve(&backend, &key)?;
                backend.open_key_blocking(&rel, &key)
            })
            .await?;
        Ok(opened.map(|(file, metadata, path)| (tokio::fs::File::from_std(file), metadata, path)))
    }

    /// What is stored at a caller's key, inspected without following it, or
    /// `None` when nothing is. A link is refused, and so is a file with more
    /// than one hard link.
    async fn key_info(&self, key: &str) -> Result<Option<local_fs::Info>, StorageError> {
        let key = key.to_string();
        self.blocking(move |backend| {
            let rel = backend.rel_for(&key)?;
            let Some(located) = backend.locate_blocking(&rel, &key)? else {
                return Ok(None);
            };
            let refused = || StorageError::InvalidStorageKey { key: key.clone() };
            match located.dir.info(&located.leaf) {
                Ok(Some(info)) if info.kind == Kind::Link => Err(refused()),
                Ok(Some(info)) if info.kind == Kind::File && info.links > 1 => Err(refused()),
                Ok(info) => Ok(info),
                Err(error) => Err(fs_error(error, &key, &located.path())),
            }
        })
        .await
    }

    /// Removes the key at `rel` and makes the removal durable. A missing
    /// file is success, and its directory is still synced when it exists,
    /// so repeating a deletion whose sync failed completes it. A link is
    /// refused; a file with other hard links loses only this one.
    fn delete_blocking(&self, rel: &str, key: &str) -> Result<(), StorageError> {
        let Some(located) = self.locate_blocking(rel, key)? else {
            return Ok(());
        };
        located.refuse_link_leaf(key)?;
        let path = located.path();
        match located.dir.remove_file(&located.leaf) {
            Ok(()) => trace_published(None, &path),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => return Err(fs_error(source, key, &path)),
        }
        sync_dir(&located.dir)
    }
}

#[async_trait]
impl BlobStore for LocalStorageBackend {
    async fn delete_blob_once(&self, key: &str) -> Result<(), StorageError> {
        // A refused key changes nothing, so it is not a single-attempt
        // failure. One filesystem removal, with no retry or background path
        // replay.
        let key = key.to_string();
        self.blocking(move |backend| {
            let rel = backend.rel_for(&key)?;
            backend
                .delete_blocking(&rel, &key)
                .map_err(|error| match error {
                    refused @ StorageError::InvalidStorageKey { .. } => refused,
                    other => StorageError::single_attempt(other),
                })
        })
        .await
    }

    fn backend(&self) -> StorageBackend {
        StorageBackend::Local
    }

    fn as_multipart(&self) -> Option<&dyn crate::MultipartBlobStore> {
        Some(self)
    }

    async fn observe_capacity(&self) -> Result<crate::StorageCapacityObservation, StorageError> {
        self.blocking(move |backend| {
            let root = match Dir::open_root_nofollow(&backend.root) {
                Ok(Some(root)) => root,
                Ok(None) => {
                    return Err(StorageError::io(
                        &backend.root,
                        std::io::Error::from(std::io::ErrorKind::NotFound),
                    ));
                }
                Err(source) => return Err(StorageError::io(&backend.root, source)),
            };
            let root_identity = root
                .identity()
                .map_err(|source| StorageError::io(&backend.root, source))?;
            let canonical_root = std::fs::canonicalize(&backend.root)
                .map_err(|source| StorageError::io(&backend.root, source))?;
            let verified_canonical = match Dir::open_root_nofollow(&canonical_root) {
                Ok(Some(dir)) => dir,
                Ok(None) => {
                    return Err(StorageError::io(
                        &backend.root,
                        std::io::Error::from(std::io::ErrorKind::NotFound),
                    ));
                }
                Err(source) => return Err(StorageError::io(&backend.root, source)),
            };
            let canonical_identity = verified_canonical
                .identity()
                .map_err(|source| StorageError::io(&backend.root, source))?;
            if canonical_identity != root_identity {
                return Err(StorageError::io(
                    &backend.root,
                    std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "local storage root changed while observing capacity",
                    ),
                ));
            }
            let stats = root
                .capacity_stats(&canonical_root)
                .map_err(|source| StorageError::io(&backend.root, source))?;
            let observed_at = OffsetDateTime::now_utc();
            let expires_at = Some(crate::capacity::default_expires_at(observed_at));
            let canonical_keys_flag = if backend.canonical_keys {
                "true"
            } else {
                "false"
            };
            let canonical_path_sha256 = format!(
                "{:x}",
                Sha256::digest(canonical_root.as_os_str().as_encoded_bytes())
            );
            let binding = crate::StorageCapacityBinding::new(
                StorageBackend::Local,
                format!("local://{}", canonical_root.to_string_lossy()),
                stats.account_identity,
                Some(stats.placement_identity),
                &[
                    ("canonical_keys", canonical_keys_flag),
                    ("canonical_path_sha256", canonical_path_sha256.as_str()),
                ],
            );
            Ok(crate::StorageCapacityObservation::caller_available(
                stats.caller_available_bytes,
                Some(stats.total_bytes),
                Some(stats.physical_free_bytes),
                binding,
                observed_at,
                expires_at,
            ))
        })
        .await
    }

    async fn put_blob(
        &self,
        key: &str,
        body: StorageByteStream,
        _options: BlobPutOptions,
    ) -> Result<BlobWriteOutcome, StorageError> {
        let located = self.prepare_blob_write(key).await?;
        let temp = TempFile::new(Arc::clone(&located.dir));
        let outcome = write_stream_to_temp(&temp, body).await?;
        let key = key.to_string();
        let temp_name = temp.name().to_string();
        let temp_path = temp.path().to_path_buf();
        let published = self
            .blocking(move |_| {
                located.refuse_link_leaf(&key)?;
                let target = located.path();
                located
                    .dir
                    .rename(&temp_name, &located.leaf)
                    .map_err(|source| StorageError::io(&target, source))?;
                trace_published(Some(&temp_path), &target);
                Ok(located)
            })
            .await;
        let located = match published {
            Ok(located) => {
                temp.published();
                located
            }
            Err(error) => return Err(error),
        };
        let dir = Arc::clone(&located.dir);
        self.blocking(move |_| sync_dir(&dir)).await?;
        Ok(outcome)
    }

    async fn put_blob_if_not_exists(
        &self,
        key: &str,
        body: StorageByteStream,
        _options: BlobPutOptions,
    ) -> Result<Option<BlobWriteOutcome>, StorageError> {
        let located = self.prepare_blob_write(key).await?;
        let temp = TempFile::new(Arc::clone(&located.dir));
        let outcome = write_stream_to_temp(&temp, body).await?;
        let key = key.to_string();
        let temp_name = temp.name().to_string();
        let temp_path = temp.path().to_path_buf();
        let published = self
            .blocking(move |_| {
                located.refuse_link_leaf(&key)?;
                let target = located.path();
                match located.dir.rename_noreplace(&temp_name, &located.leaf) {
                    Ok(()) => {
                        trace_published(Some(&temp_path), &target);
                        Ok(true)
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
                    Err(source) => Err(publish_error(&target, source)),
                }
            })
            .await;
        let dir = Arc::clone(&temp.dir);
        match published {
            Ok(true) => {
                temp.published();
                // One directory sync covers the new entry and the temp
                // removal. The key now exists, so a retry would find it
                // taken: a failed sync reports a non-retryable,
                // outcome-unknown error.
                self.blocking(move |_| sync_dir(&dir).map_err(StorageError::single_attempt))
                    .await?;
                Ok(Some(outcome))
            }
            Ok(false) => {
                temp.remove().await;
                // Make the existing entry this call observed durable too.
                self.blocking(move |_| sync_dir(&dir)).await?;
                Ok(None)
            }
            Err(error) => {
                temp.remove().await;
                Err(error)
            }
        }
    }

    async fn get_blob(&self, key: &str) -> Result<BlobBody, StorageError> {
        let Some((file, metadata, path)) = self.open_key(key, Self::rel_for).await? else {
            return Err(StorageError::MissingBlob {
                key: key.to_string(),
            });
        };
        let length = metadata.len();
        let metadata = Some(blob_metadata(key, &metadata));
        let stream = ReaderStream::with_capacity(file, READ_BUFFER_SIZE)
            .map(move |chunk| chunk.map_err(|source| StorageError::io(&path, source)));

        Ok(BlobBody {
            key: key.to_string(),
            metadata,
            body: StorageByteStream::with_size_hint(Box::pin(stream), length),
        })
    }

    async fn get_blob_range(
        &self,
        key: &str,
        range: std::ops::Range<u64>,
    ) -> Result<BlobBody, StorageError> {
        if range.end < range.start {
            return Err(StorageError::PreconditionFailed {
                key: key.to_string(),
                condition: "range end is before range start".to_string(),
            });
        }

        let Some((mut file, metadata, path)) = self.open_key(key, Self::rel_for).await? else {
            return Err(StorageError::MissingBlob {
                key: key.to_string(),
            });
        };
        file.seek(SeekFrom::Start(range.start))
            .await
            .map_err(|source| StorageError::io(&path, source))?;
        let length = range.end.min(metadata.len()).saturating_sub(range.start);
        let stream =
            ReaderStream::with_capacity(file.take(range.end - range.start), READ_BUFFER_SIZE)
                .map(move |chunk| chunk.map_err(|source| StorageError::io(&path, source)));

        Ok(BlobBody {
            key: key.to_string(),
            metadata: Some(blob_metadata(key, &metadata)),
            body: StorageByteStream::with_size_hint(Box::pin(stream), length),
        })
    }

    async fn blob_exists(&self, key: &str) -> Result<bool, StorageError> {
        Ok(self
            .key_info(key)
            .await?
            .is_some_and(|info| info.kind == Kind::File))
    }

    async fn head_blob(&self, key: &str) -> Result<Option<BlobMetadata>, StorageError> {
        Ok(self.key_info(key).await?.map(|info| BlobMetadata {
            key: key.to_string(),
            size_bytes: Some(info.len),
            sha256_hex: None,
            etag: None,
            last_modified: info.modified.map(OffsetDateTime::from),
        }))
    }

    async fn list_blobs_page(
        &self,
        prefix: &str,
        continuation: Option<String>,
        limit: usize,
    ) -> Result<BlobListPage, StorageError> {
        if limit == 0 {
            return Err(StorageError::PreconditionFailed {
                key: prefix.to_string(),
                condition: "list limit must be greater than zero".to_string(),
            });
        }

        self.collect_blob_page(prefix, continuation, limit).await
    }

    async fn copy_blob(&self, from: &str, to: &str) -> Result<(), StorageError> {
        let from = from.to_string();
        let to_key = to.to_string();
        let (mut source, source_path, located) = self
            .blocking(move |backend| {
                backend.ensure_internal_dir();
                backend.check_write_key(&to_key)?;
                let from_rel = backend.rel_for(&from)?;
                let to_rel = backend.rel_for(&to_key)?;
                check_leaf(&to_rel, &to_key)?;
                // Refuse a bad source before preparing the destination.
                let (source, _, path) = backend
                    .open_key_blocking(&from_rel, &from)?
                    .ok_or(StorageError::MissingBlob { key: from })?;
                let located = backend.prepare_blocking(&to_rel, &to_key)?;
                Ok((source, path, located))
            })
            .await?;
        let temp = TempFile::new(Arc::clone(&located.dir));
        temp.run_blocking(move |dir, name| {
            let mut output = dir.create_new(name)?;
            std::io::copy(&mut source, &mut output)?;
            output.sync_all()
        })
        .await
        .map_err(|source| StorageError::io(&source_path, source))?;
        trace(DurabilityStep::FileSynced, temp.path());

        let key = to.to_string();
        let temp_name = temp.name().to_string();
        let temp_path = temp.path().to_path_buf();
        let located = self
            .blocking(move |_| {
                located.refuse_link_leaf(&key)?;
                let target = located.path();
                located
                    .dir
                    .rename(&temp_name, &located.leaf)
                    .map_err(|source| StorageError::io(&target, source))?;
                trace_published(Some(&temp_path), &target);
                Ok(located)
            })
            .await?;
        temp.published();
        self.blocking(move |_| sync_dir(&located.dir)).await
    }

    async fn delete_blob(&self, key: &str) -> Result<(), StorageError> {
        let key = key.to_string();
        self.blocking(move |backend| {
            let rel = backend.rel_for(&key)?;
            backend.delete_blocking(&rel, &key)
        })
        .await
    }
}

/// Provider metadata for the regular file at `key`.
fn blob_metadata(key: &str, metadata: &std::fs::Metadata) -> BlobMetadata {
    BlobMetadata {
        key: key.to_string(),
        size_bytes: Some(metadata.len()),
        sha256_hex: None,
        etag: None,
        // Modification time is optional on filesystems that cannot supply it.
        last_modified: metadata.modified().ok().map(OffsetDateTime::from),
    }
}

#[async_trait]
impl ObjectStorage for LocalStorageBackend {
    async fn put_object(
        &self,
        object: StoredObject,
        bytes: Vec<u8>,
    ) -> Result<StoredObject, StorageError> {
        self.put_blob(
            &object.storage_key,
            StorageByteStream::from_bytes(bytes),
            BlobPutOptions::default(),
        )
        .await?;
        Ok(object)
    }

    async fn get_object(&self, object: &StoredObject) -> Result<StorageObjectBody, StorageError> {
        let body = self.get_blob(&object.storage_key).await?;
        let bytes = collect_storage_stream(body.body).await?;
        Ok(StorageObjectBody {
            object: object.clone(),
            bytes: Vec::from(bytes),
        })
    }

    async fn delete_object(&self, object: &StoredObject) -> Result<(), StorageError> {
        self.delete_blob(&object.storage_key).await
    }
}

#[async_trait]
impl StreamingObjectStore for LocalStorageBackend {
    async fn put_object_stream(
        &self,
        bucket: &str,
        key: &str,
        content_type: Option<String>,
        metadata: ObjectMetadata,
        stream: StorageByteStream,
    ) -> Result<ObjectInfo, StorageError> {
        let mut writer = self
            .create_multipart_object(bucket, key, content_type, metadata)
            .await?;
        let mut stream = stream.into_inner();

        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(bytes) => {
                    if let Err(err) = writer.write_chunk(bytes).await {
                        // Abort is best effort so the caller receives the original error.
                        let _ = writer.abort().await;
                        return Err(err);
                    }
                }
                Err(err) => {
                    // Abort is best effort so the caller receives the original error.
                    let _ = writer.abort().await;
                    return Err(err);
                }
            }
        }

        writer.complete().await
    }

    async fn create_multipart_object(
        &self,
        bucket: &str,
        key: &str,
        content_type: Option<String>,
        metadata: ObjectMetadata,
    ) -> Result<BoxedMultipartWriter, StorageError> {
        let bucket_name = bucket.to_string();
        let object_key = key.to_string();
        let (object, metadata_location) = self
            .blocking(move |backend| {
                backend.ensure_internal_dir();
                let object_rel = backend.object_rel_for(&bucket_name, &object_key)?;
                let metadata_rel = backend.object_metadata_rel_for(&bucket_name, &object_key)?;
                backend.check_write_key(&object_rel)?;
                check_leaf(&object_rel, &object_key)?;
                Ok((
                    backend.prepare_blocking(&object_rel, &object_key)?,
                    backend.prepare_blocking(&metadata_rel, &object_key)?,
                ))
            })
            .await?;
        let temp = TempFile::new(Arc::clone(&object.dir));
        let metadata_temp = TempFile::new(Arc::clone(&metadata_location.dir));
        let file = temp.create().await?;

        Ok(Box::new(LocalMultipartWriter {
            backend: self.clone(),
            bucket: bucket.to_string(),
            key: key.to_string(),
            content_type,
            metadata,
            object,
            temp,
            metadata_location,
            metadata_temp,
            file,
            hasher: Sha256::new(),
            size_bytes: 0,
        }))
    }

    async fn get_object_range(
        &self,
        bucket: &str,
        key: &str,
        range: std::ops::Range<u64>,
    ) -> Result<ObjectRangeBody, StorageError> {
        if range.end < range.start {
            return Err(StorageError::PreconditionFailed {
                key: format!("{bucket}/{key}"),
                condition: "range end is before range start".to_string(),
            });
        }

        // The object file is opened, without following links, before its
        // metadata is read, so a key through a link is refused either way.
        let bucket_name = bucket.to_string();
        let Some((mut file, _, object_path)) = self
            .open_key(key, move |backend, key| {
                backend.object_rel_for(&bucket_name, key)
            })
            .await?
        else {
            return Err(StorageError::MissingBlob {
                key: format!("{bucket}/{key}"),
            });
        };
        let object = self.get_object_metadata(bucket, key).await?;
        if range.start > object.size_bytes {
            return Err(StorageError::PreconditionFailed {
                key: format!("{bucket}/{key}"),
                condition: "range start is beyond object size".to_string(),
            });
        }
        let end = range.end.min(object.size_bytes);
        let length = end.saturating_sub(range.start);
        file.seek(SeekFrom::Start(range.start))
            .await
            .map_err(|source| StorageError::io(&object_path, source))?;
        let stream = ReaderStream::with_capacity(file.take(length), READ_BUFFER_SIZE)
            .map(move |chunk| chunk.map_err(|source| StorageError::io(&object_path, source)));

        let total_size = object.size_bytes;
        Ok(ObjectRangeBody {
            object,
            range: ObjectContentRange {
                start: range.start,
                end,
                total_size,
            },
            content_length: length,
            body: StorageByteStream::with_size_hint(Box::pin(stream), length),
        })
    }

    async fn get_object_metadata(
        &self,
        bucket: &str,
        key: &str,
    ) -> Result<ObjectInfo, StorageError> {
        let bucket_name = bucket.to_string();
        let Some((mut file, _, metadata_path)) = self
            .open_key(key, move |backend, key| {
                backend.object_metadata_rel_for(&bucket_name, key)
            })
            .await?
        else {
            return Err(StorageError::MissingBlob {
                key: format!("{bucket}/{key}"),
            });
        };
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .await
            .map_err(|source| StorageError::io(&metadata_path, source))?;
        serde_json::from_slice(&bytes).map_err(|source| StorageError::Provider {
            backend: StorageBackend::Local.as_str().to_string(),
            message: format!("local object metadata is invalid: {source}"),
            retryable: false,
        })
    }

    async fn list_objects(
        &self,
        bucket: &str,
        prefix: &str,
    ) -> Result<Vec<ObjectInfo>, StorageError> {
        validate_object_bucket(bucket)?;
        crate::blob::validate_blob_prefix(prefix)?;
        let start_key = listing_start_key(prefix).to_string();
        let mut start: Vec<String> = vec![bucket.to_string()];
        start.extend(
            start_key
                .split('/')
                .filter(|name| !name.is_empty())
                .map(str::to_string),
        );
        let prefix_owned = prefix.to_string();
        let keys = self
            .blocking(move |backend| {
                backend.check_root_name(&start[0])?;
                refuse_colon(&prefix_owned)?;
                let components: Vec<&str> = start.iter().map(String::as_str).collect();
                let Some(start_dir) = backend.open_dir_blocking(&components, &prefix_owned)? else {
                    return Ok(Vec::new());
                };
                let mut keys = Vec::new();
                let mut stack = vec![(start_dir, start_key)];
                while let Some((dir, dir_key)) = stack.pop() {
                    let entries = match dir.entries() {
                        Ok(entries) => entries,
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                        Err(source) => return Err(StorageError::io(dir.path(), source)),
                    };
                    for entry in entries {
                        let Some(name) = entry.name.to_str() else {
                            continue;
                        };
                        if cfg!(windows) && !crate::blob::is_portable_component(name) {
                            continue;
                        }
                        let key = if dir_key.is_empty() {
                            name.to_string()
                        } else {
                            format!("{dir_key}/{name}")
                        };
                        if validate_blob_key(&key).is_err() {
                            continue;
                        }
                        match entry.kind {
                            Kind::File => {
                                if !is_temp_file_name(name) && key.starts_with(&prefix_owned) {
                                    keys.push(key);
                                }
                            }
                            Kind::Dir if directory_may_match(&key, &prefix_owned) => {
                                match dir.child_dir(name) {
                                    Ok(Some(child)) => stack.push((child, key)),
                                    Ok(None) => {}
                                    Err(err) if local_fs::is_refusal(&err) => {}
                                    Err(source) => {
                                        return Err(StorageError::io(dir.child_path(name), source));
                                    }
                                }
                            }
                            // Links are neither listed nor entered.
                            _ => {}
                        }
                    }
                }
                Ok(keys)
            })
            .await?;

        let mut objects = Vec::new();
        for key in keys {
            if let Ok(info) = self.get_object_metadata(bucket, &key).await {
                objects.push(info);
            }
        }
        objects.sort_by(|left, right| left.key.cmp(&right.key));
        Ok(objects)
    }

    async fn delete_object(&self, bucket: &str, key: &str) -> Result<(), StorageError> {
        let bucket = bucket.to_string();
        let key = key.to_string();
        self.blocking(move |backend| {
            let object_rel = backend.object_rel_for(&bucket, &key)?;
            let metadata_rel = backend.object_metadata_rel_for(&bucket, &key)?;
            // Both are checked before either is removed.
            if let Some(located) = backend.locate_blocking(&object_rel, &key)? {
                located.refuse_link_leaf(&key)?;
            }
            if let Some(located) = backend.locate_blocking(&metadata_rel, &key)? {
                located.refuse_link_leaf(&key)?;
            }
            backend.delete_blocking(&object_rel, &key)?;
            backend.delete_blocking(&metadata_rel, &key)
        })
        .await
    }
}

struct LocalMultipartWriter {
    backend: LocalStorageBackend,
    bucket: String,
    key: String,
    content_type: Option<String>,
    metadata: ObjectMetadata,
    object: Located,
    /// Removes the staged object if the writer is dropped unfinished.
    temp: TempFile,
    metadata_location: Located,
    /// Removes the staged metadata if the writer is dropped unfinished.
    metadata_temp: TempFile,
    file: tokio::fs::File,
    hasher: Sha256,
    size_bytes: u64,
}

#[async_trait]
impl MultipartWriter for LocalMultipartWriter {
    async fn write_chunk(&mut self, bytes: Bytes) -> Result<(), StorageError> {
        self.size_bytes = self
            .size_bytes
            .saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
        self.hasher.update(&bytes);
        self.file
            .write_all(&bytes)
            .await
            .map_err(|source| StorageError::io(self.temp.path(), source))
    }

    async fn complete(mut self: Box<Self>) -> Result<ObjectInfo, StorageError> {
        self.file
            .flush()
            .await
            .map_err(|source| StorageError::io(self.temp.path(), source))?;
        sync_file(&self.file, self.temp.path()).await?;

        let sha256_hex = format!("{:x}", self.hasher.finalize());
        let object = ObjectInfo {
            bucket: self.bucket.clone(),
            key: self.key.clone(),
            content_type: self.content_type.clone(),
            metadata: self.metadata.clone(),
            size_bytes: self.size_bytes,
            sha256_hex: sha256_hex.clone(),
            etag: Some(sha256_hex),
            last_modified: OffsetDateTime::now_utc(),
        };

        write_object_metadata(&self.metadata_temp, &object).await?;

        // The metadata is made durable before the object can appear:
        // listings read the object tree and skip an object that has no
        // metadata. Its file was synced when written; it is renamed into
        // place and its directory synced before the object is renamed, and
        // the object's directory is synced last. A failure, crash or power
        // loss at any step can leave metadata for an object that is not
        // there, which reads report as missing and the next completion for
        // the key replaces, but never the object without its metadata. A
        // failure or cancellation before each rename removes the staged
        // files that remain.
        let metadata_location = Located {
            dir: Arc::clone(&self.metadata_location.dir),
            leaf: self.metadata_location.leaf.clone(),
        };
        let key = self.key.clone();
        let from = self.metadata_temp.name().to_string();
        let from_path = self.metadata_temp.path().to_path_buf();
        self.backend
            .blocking(move |_| publish_renamed(&metadata_location, &from, &from_path, &key))
            .await?;
        self.metadata_temp.mark_published();
        let metadata_dir = Arc::clone(&self.metadata_location.dir);
        self.backend
            .blocking(move |_| sync_dir(&metadata_dir))
            .await?;

        let object_location = Located {
            dir: Arc::clone(&self.object.dir),
            leaf: self.object.leaf.clone(),
        };
        let key = self.key.clone();
        let from = self.temp.name().to_string();
        let from_path = self.temp.path().to_path_buf();
        self.backend
            .blocking(move |_| publish_renamed(&object_location, &from, &from_path, &key))
            .await?;
        self.temp.mark_published();
        let object_dir = Arc::clone(&self.object.dir);
        self.backend
            .blocking(move |_| sync_dir(&object_dir))
            .await?;

        Ok(object)
    }

    async fn abort(self: Box<Self>) -> Result<(), StorageError> {
        let writer = *self;
        drop(writer.file);
        let temp = writer.temp;
        let metadata_temp = writer.metadata_temp;
        writer
            .backend
            .blocking(move |_| {
                for staged in [&temp, &metadata_temp] {
                    match staged.dir().remove_file(staged.name()) {
                        Ok(()) => {}
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                        Err(source) => return Err(StorageError::io(staged.path(), source)),
                    }
                }
                let (mut temp, mut metadata_temp) = (temp, metadata_temp);
                temp.mark_published();
                metadata_temp.mark_published();
                Ok(())
            })
            .await
    }
}

/// Renames the staged file `from` over `location`'s leaf, refusing a leaf
/// that is a link.
fn publish_renamed(
    location: &Located,
    from: &str,
    from_path: &Path,
    key: &str,
) -> Result<(), StorageError> {
    location.refuse_link_leaf(key)?;
    let target = location.path();
    location
        .dir
        .rename(from, &location.leaf)
        .map_err(|source| StorageError::io(&target, source))?;
    trace_published(Some(from_path), &target);
    Ok(())
}

impl LocalStorageBackend {
    /// Opens the directory `components` below the root, creating what is
    /// missing, and makes its entry, and each ancestor's entry up to the
    /// root, durable before returning it.
    ///
    /// Every component is opened relative to its parent's held handle
    /// without following links, and created there when missing, so a link
    /// anywhere on the way is refused and nothing is ever created outside
    /// the root. The root is created by its path when it is missing.
    ///
    /// Each directory from the deepest upward has its entry synced in its
    /// parent until the walk reaches the root or a directory this backend
    /// remembers as durable. A directory that existed is synced too, because
    /// another writer may have created it and not synced it yet. A directory
    /// found missing is forgotten before it is created, so a concurrent call
    /// cannot trust it before this call has synced its entry. The root's own
    /// entry is synced only when this call created the root. Directories are
    /// remembered only after their whole chain synced, so a failed sync is
    /// retried by the next write.
    ///
    /// The memory assumes nothing outside this backend removes directories
    /// under the root while it runs: a remembered directory removed and
    /// recreated elsewhere, and still present when checked, remains trusted.
    pub(crate) fn prepare_dir_blocking(
        &self,
        components: &[&str],
        key: &str,
    ) -> Result<Arc<Dir>, StorageError> {
        let mut root_created = false;
        let root = match self.open_root()? {
            Some(root) => root,
            None => {
                std::fs::create_dir_all(&self.root)
                    .map_err(|source| StorageError::io(&self.root, source))?;
                root_created = true;
                self.open_root()?
                    .ok_or_else(|| StorageError::MissingParent {
                        path: self.root.clone(),
                    })?
            }
        };
        let mut chain: Vec<(Dir, bool)> = vec![(root, root_created)];
        for name in components {
            let parent = &chain.last().expect("the root").0;
            let path = parent.child_path(name);
            let opened = parent
                .child_dir(name)
                .map_err(|error| fs_error(error, key, &path))?;
            let (child, created) = match opened {
                Some(child) => (child, false),
                None => {
                    self.forget_durable(&path);
                    let created = parent
                        .create_dir(name)
                        .map_err(|source| StorageError::io(&path, source))?;
                    let child = parent
                        .child_dir(name)
                        .map_err(|error| fs_error(error, key, &path))?
                        .ok_or_else(|| {
                            StorageError::io(
                                &path,
                                std::io::Error::from(std::io::ErrorKind::NotADirectory),
                            )
                        })?;
                    (child, created)
                }
            };
            chain.push((child, created));
        }

        let mut synced = Vec::new();
        for index in (1..chain.len()).rev() {
            let (dir, created) = &chain[index];
            if !created && self.is_durable_dir(dir.path()) {
                break;
            }
            sync_dir(&chain[index - 1].0)?;
            synced.push(dir.path().to_path_buf());
        }
        if root_created {
            sync_dir_blocking(entry_dir(&self.root)?)?;
        }

        let mut durable = self
            .durable_dirs
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if durable.len().saturating_add(synced.len()) > MAX_DURABLE_DIRS {
            durable.clear();
        }
        durable.extend(synced);
        drop(durable);
        Ok(Arc::new(chain.pop().expect("the root").0))
    }

    fn is_durable_dir(&self, dir: &Path) -> bool {
        self.durable_dirs
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .contains(dir)
    }

    fn forget_durable(&self, dir: &Path) {
        self.durable_dirs
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .remove(dir);
    }
}

/// A temporary file a write owns until it publishes it, named
/// `.<uuid>.uploading` in the target's held directory. Dropping the guard
/// before then, as a failed write or a cancelled or dropped write future
/// does, removes the file through the same directory handle, so an
/// abandoned write leaves nothing behind.
pub(crate) struct TempFile {
    dir: Arc<Dir>,
    name: String,
    path: PathBuf,
    /// Set once the file is renamed into place or removed on purpose.
    released: bool,
    /// Set when the guard is dropped while it still owns the file; a blocking
    /// operation still running then removes what it created.
    abandoned: Arc<AtomicBool>,
}

impl TempFile {
    pub(crate) fn new(dir: Arc<Dir>) -> Self {
        let name = temp_file_name();
        let path = dir.child_path(&name);
        Self {
            dir,
            name,
            path,
            released: false,
            abandoned: Arc::new(AtomicBool::new(false)),
        }
    }

    /// The file's path, for diagnostics and tracing only.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn dir(&self) -> &Arc<Dir> {
        &self.dir
    }

    /// Runs `operation`, which may create the file, on the blocking pool. A
    /// blocking task cannot be cancelled, so if this guard is dropped while
    /// it runs, the task removes the file once `operation` returns.
    pub(crate) async fn run_blocking<T, F>(&self, operation: F) -> std::io::Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Dir, &str) -> std::io::Result<T> + Send + 'static,
    {
        let dir = Arc::clone(&self.dir);
        let name = self.name.clone();
        let abandoned = Arc::clone(&self.abandoned);
        tokio::task::spawn_blocking(move || {
            let result = operation(&dir, &name);
            // Pairs with the store in `Drop`: either the guard sees this
            // file and removes it, or this task sees the guard gone.
            if abandoned.load(Ordering::SeqCst) {
                // A cancelled writer can only attempt a best-effort unlink.
                let _ = dir.remove_file(&name);
            }
            result
        })
        .await
        .map_err(std::io::Error::other)?
    }

    /// Creates the file for writing.
    pub(crate) async fn create(&self) -> Result<tokio::fs::File, StorageError> {
        self.run_blocking(|dir, name| dir.create_new(name))
            .await
            .map(tokio::fs::File::from_std)
            .map_err(|source| StorageError::io(&self.path, source))
    }

    /// Records that the file was renamed into place, so dropping the guard
    /// leaves the published path alone.
    pub(crate) fn mark_published(&mut self) {
        self.released = true;
    }

    /// Consumes the guard after the file was renamed into place.
    pub(crate) fn published(mut self) {
        self.mark_published();
    }

    /// Removes the file, ignoring a failure. If this is cancelled, dropping
    /// the guard still removes it.
    pub(crate) async fn remove(mut self) {
        let dir = Arc::clone(&self.dir);
        let name = self.name.clone();
        // Best-effort unlink of a unique temporary name.
        let _ = tokio::task::spawn_blocking(move || dir.remove_file(&name)).await;
        self.released = true;
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        self.abandoned.store(true, Ordering::SeqCst);
        // Blocking on purpose: `Drop` cannot await, and a spawned removal
        // may never run if the runtime is shutting down. It is one unlink of a
        // unique name; a write still in flight keeps its descriptor and
        // finishes harmlessly.
        // Best-effort unlink of a unique temporary name.
        let _ = self.dir.remove_file(&self.name);
    }
}

async fn write_stream_to_temp(
    temp: &TempFile,
    body: StorageByteStream,
) -> Result<BlobWriteOutcome, StorageError> {
    let temp_path = temp.path();
    let mut file = temp.create().await?;
    let mut stream = body.into_inner();
    let mut hasher = Sha256::new();
    let mut size_bytes = 0_u64;

    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        size_bytes = size_bytes.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
        hasher.update(&chunk);
        file.write_all(&chunk)
            .await
            .map_err(|source| StorageError::io(temp_path, source))?;
    }

    file.flush()
        .await
        .map_err(|source| StorageError::io(temp_path, source))?;
    sync_file(&file, temp_path).await?;

    Ok(BlobWriteOutcome {
        size_bytes,
        sha256_hex: format!("{:x}", hasher.finalize()),
    })
}

async fn write_object_metadata(temp: &TempFile, object: &ObjectInfo) -> Result<(), StorageError> {
    let path = temp.path();
    let bytes = serde_json::to_vec(object).map_err(|source| StorageError::Provider {
        backend: StorageBackend::Local.as_str().to_string(),
        message: format!("local object metadata could not be serialized: {source}"),
        retryable: false,
    })?;
    let mut file = temp.create().await?;
    file.write_all(&bytes)
        .await
        .map_err(|source| StorageError::io(path, source))?;
    file.flush()
        .await
        .map_err(|source| StorageError::io(path, source))?;
    sync_file(&file, path).await
}

/// Whether `path` names a temporary upload file this backend writes. Only the
/// exact `.<uuid>.uploading` form qualifies; any other name, including one
/// that merely ends in `.uploading`, is a caller's object.
#[cfg(all(test, unix))]
fn is_uploading_temp_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(is_temp_file_name)
}

fn is_older_than(modified: Option<SystemTime>, now: SystemTime, older_than: Duration) -> bool {
    modified
        // A future timestamp is ineligible for stale-file cleanup.
        .and_then(|modified| now.duration_since(modified).ok())
        .is_some_and(|age| age >= older_than)
}

/// Flushes a written file's data and metadata to stable storage before it is
/// published under its final name.
async fn sync_file(file: &tokio::fs::File, path: &Path) -> Result<(), StorageError> {
    file.sync_all()
        .await
        .map_err(|source| StorageError::io(path, source))?;
    trace(DurabilityStep::FileSynced, path);
    Ok(())
}

/// Makes a creation, rename, link or removal of an entry in the held
/// directory `dir` durable; see [`sync_dir_blocking`] for the platforms and
/// errors.
pub(crate) fn sync_dir(dir: &Dir) -> Result<(), StorageError> {
    #[cfg(test)]
    async_poll_guard::assert_off_async_worker("sync_dir");
    #[cfg(unix)]
    {
        #[cfg(test)]
        if durability_log::take_injected_failure(dir.path()) {
            return Err(StorageError::io(
                dir.path(),
                std::io::Error::from_raw_os_error(5),
            ));
        }
        match dir.sync() {
            Ok(()) => trace(DurabilityStep::DirSynced, dir.path()),
            Err(err) if directory_sync_unsupported(&err) => {}
            Err(source) => return Err(StorageError::io(dir.path(), source)),
        }
    }
    #[cfg(not(unix))]
    dir.sync()
        .map_err(|source| StorageError::io(dir.path(), source))?;
    Ok(())
}

/// Makes a creation, rename, link or removal of an entry in `dir` durable.
/// Used only for the directory holding the root, which is outside it.
///
/// Directory entries are synced on Unix only. Other platforms do not expose a
/// directory sync through the standard library and rely on the file system to
/// persist the entry. A file system that cannot sync directories, and reports
/// `EINVAL` or `EBADF` from the directory fsync, is accepted as is, the way
/// PostgreSQL treats it; any other error, including failing to open the
/// directory, fails the operation.
pub(crate) fn sync_dir_blocking(dir: &Path) -> Result<(), StorageError> {
    #[cfg(test)]
    async_poll_guard::assert_off_async_worker("sync_dir_blocking");
    #[cfg(unix)]
    {
        #[cfg(test)]
        if durability_log::take_injected_failure(dir) {
            return Err(StorageError::io(dir, std::io::Error::from_raw_os_error(5)));
        }
        let handle = std::fs::File::open(dir).map_err(|source| StorageError::io(dir, source))?;
        match handle.sync_all() {
            Ok(()) => trace(DurabilityStep::DirSynced, dir),
            Err(err) if directory_sync_unsupported(&err) => {}
            Err(source) => return Err(StorageError::io(dir, source)),
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// Whether `EBADF` is 9 and `EINVAL` is 22 on this target. Only the targets
/// listed are confirmed; on any other Unix target no directory sync error is
/// tolerated.
#[cfg(unix)]
const KNOWN_DIRECTORY_SYNC_ERRNOS: bool = cfg!(any(
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "dragonfly",
    target_os = "illumos",
    target_os = "solaris",
    target_os = "aix"
));

/// Whether a directory fsync failed because the file system does not support
/// syncing directories, reported as `EBADF` (9) or `EINVAL` (22). This holds
/// only on the targets in [`KNOWN_DIRECTORY_SYNC_ERRNOS`]; elsewhere it is
/// always false, so a directory sync failure fails the operation.
#[cfg(unix)]
fn directory_sync_unsupported(err: &std::io::Error) -> bool {
    const EBADF: i32 = 9;
    const EINVAL: i32 = 22;
    KNOWN_DIRECTORY_SYNC_ERRNOS && matches!(err.raw_os_error(), Some(EBADF | EINVAL))
}

/// The directory whose entry names `path`.
fn entry_dir(path: &Path) -> Result<&Path, StorageError> {
    match path.parent() {
        Some(parent) if parent.as_os_str().is_empty() => Ok(Path::new(".")),
        Some(parent) => Ok(parent),
        None => Err(StorageError::MissingParent { path: path.into() }),
    }
}

/// A durability step of a local write, recorded by tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DurabilityStep {
    FileSynced,
    /// Directory syncs run on Unix only.
    #[cfg_attr(not(unix), allow(dead_code))]
    DirSynced,
    /// The file that the next `Published` step renamed or linked into place.
    PublishedFrom,
    Published,
}

/// Records that `path` was renamed or linked from `from`, or removed when
/// `from` is `None`, into its final state.
pub(crate) fn trace_published(from: Option<&Path>, path: &Path) {
    if let Some(from) = from {
        trace(DurabilityStep::PublishedFrom, from);
    }
    trace(DurabilityStep::Published, path);
}

pub(crate) fn trace(step: DurabilityStep, path: &Path) {
    #[cfg(test)]
    durability_log::record(step, path);
    #[cfg(not(test))]
    let _ = (step, path);
}

/// Test-only record of the sync and publication order of local writes.
/// Its injection and inspection helpers are used by the Unix durability
/// tests only.
#[cfg(test)]
#[cfg_attr(not(unix), allow(dead_code))]
mod durability_log {
    use std::{
        path::{Path, PathBuf},
        sync::Mutex,
    };

    use super::DurabilityStep;

    static EVENTS: Mutex<Vec<(DurabilityStep, PathBuf)>> = Mutex::new(Vec::new());
    static FAILING_DIR_SYNCS: Mutex<Vec<(PathBuf, usize)>> = Mutex::new(Vec::new());

    /// Makes the next sync of the directory `dir` fail with `EIO`.
    pub(super) fn fail_next_dir_sync(dir: &Path) {
        fail_dir_sync_after_skipping(dir, 0);
    }

    /// Skips `skip` syncs of `dir`, then makes the following sync fail with `EIO`.
    pub(super) fn fail_dir_sync_after_skipping(dir: &Path, skip: usize) {
        FAILING_DIR_SYNCS
            .lock()
            .expect("injected failures")
            .push((dir.to_path_buf(), skip));
    }

    pub(super) fn take_injected_failure(dir: &Path) -> bool {
        let mut failing = FAILING_DIR_SYNCS.lock().expect("injected failures");
        match failing.iter().position(|(path, _)| path == dir) {
            Some(index) => {
                if failing[index].1 == 0 {
                    failing.remove(index);
                    true
                } else {
                    failing[index].1 -= 1;
                    false
                }
            }
            None => false,
        }
    }

    pub(super) fn record(step: DurabilityStep, path: &Path) {
        EVENTS
            .lock()
            .expect("durability log")
            .push((step, path.to_path_buf()));
    }

    /// Removes and returns the steps recorded at or below `root`, in order.
    pub(super) fn take_under(root: &Path) -> Vec<(DurabilityStep, PathBuf)> {
        let mut events = EVENTS.lock().expect("durability log");
        let (mine, others) = events
            .drain(..)
            .partition(|(_, path): &(DurabilityStep, PathBuf)| path.starts_with(root));
        *events = others;
        mine
    }
}

#[cfg(all(test, unix))]
mod durability_tests;

/// Test-only record of the work each local listing page does, by root.
#[cfg(test)]
pub(crate) mod listing_log {
    use std::{
        path::{Path, PathBuf},
        sync::Mutex,
    };

    pub(crate) use super::listing::ListingWork as PageWork;

    static PAGES: Mutex<Vec<(PathBuf, PageWork)>> = Mutex::new(Vec::new());

    pub(crate) fn record(root: &Path, work: PageWork) {
        PAGES
            .lock()
            .expect("listing log")
            .push((root.to_path_buf(), work));
    }

    /// Removes and returns the pages recorded for `root`, in order.
    #[cfg(not(windows))]
    pub(crate) fn take(root: &Path) -> Vec<PageWork> {
        let mut pages = PAGES.lock().expect("listing log");
        let (mine, others) = pages
            .drain(..)
            .partition(|(recorded, _): &(PathBuf, PageWork)| recorded == root);
        *pages = others;
        mine.into_iter().map(|(_, work)| work).collect()
    }
}

/// Test-only hook that runs once a key's directory is resolved and before
/// the operation uses it, to replace directories while an operation runs.
#[cfg(test)]
pub(crate) mod race_hook {
    use std::{
        path::{Path, PathBuf},
        sync::Mutex,
    };

    type Hook = Box<dyn FnOnce() + Send>;

    static HOOKS: Mutex<Vec<(PathBuf, Hook)>> = Mutex::new(Vec::new());

    /// Runs `hook` the next time an operation under `root` resolves a key.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn set(root: &Path, hook: impl FnOnce() + Send + 'static) {
        HOOKS
            .lock()
            .expect("race hooks")
            .push((root.to_path_buf(), Box::new(hook)));
    }

    pub(crate) fn fire(root: &Path) {
        let hook = {
            let mut hooks = HOOKS.lock().expect("race hooks");
            hooks
                .iter()
                .position(|(hooked, _)| hooked == root)
                .map(|index| hooks.remove(index).1)
        };
        if let Some(hook) = hook {
            hook();
        }
    }
}

/// Test-only guard that marks the current thread while polling an async local
/// storage future, so any blocking filesystem helper called directly on the
/// async runtime thread fails immediately.
#[cfg(test)]
pub(crate) mod async_poll_guard {
    use std::{cell::Cell, future::Future};

    thread_local! {
        static IN_ASYNC_POLL: Cell<bool> = const { Cell::new(false) };
    }

    pub(crate) fn assert_off_async_worker(operation: &str) {
        IN_ASYNC_POLL.with(|flag| {
            assert!(
                !flag.get(),
                "blocking local filesystem operation {operation} ran on an async worker thread"
            );
        });
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) async fn run_guarded<F: Future>(future: F) -> F::Output {
        struct Reset(bool);
        impl Drop for Reset {
            fn drop(&mut self) {
                IN_ASYNC_POLL.with(|flag| flag.set(self.0));
            }
        }
        let mut future = std::pin::pin!(future);
        std::future::poll_fn(|cx| {
            let previous = IN_ASYNC_POLL.with(|flag| flag.replace(true));
            let _reset = Reset(previous);
            future.as_mut().poll(cx)
        })
        .await
    }
}

/// A directory replaced by a link to outside the root after an operation
/// resolved it never redirects the operation: it keeps using the directory
/// handle it holds.
#[cfg(all(test, unix))]
mod race_tests;

#[cfg(test)]
mod resume_tests;

// These build backends with `LocalStorageBackend::new`, absent on Windows.
#[cfg(all(test, not(windows)))]
mod listing_work_tests;

#[cfg(all(test, windows))]
mod windows_construction_tests;

#[cfg(test)]
mod publish_error_tests;

mod listing;
#[cfg(test)]
use listing::Resume;
use listing::{directory_may_match, listing_start_key};
