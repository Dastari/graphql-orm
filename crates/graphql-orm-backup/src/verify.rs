use std::collections::HashMap;

use crate::{
    BackupByteLimit, BackupCancellation, BackupError, BackupRepository, BackupSnapshotManifest,
    DEFAULT_OBJECT_CONCURRENCY, ManifestAuthenticator, RepositoryLock, RepositoryLockOptions,
    manifest::required_authenticator, verify_manifest_authenticity,
};
use futures_util::{StreamExt, TryStreamExt, stream};
use graphql_orm_storage::StorageByteStream;
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[derive(Clone, Debug, Eq, PartialEq)]
/// Verification concurrency settings.
pub struct VerificationOptions {
    /// Maximum number of concurrent blob checksum reads.
    pub blob_concurrency: usize,
    /// Repository lock settings. Verification holds the repository lock so
    /// that no prune, deletion or compaction removes blobs while it reads.
    pub lock: RepositoryLockOptions,
    /// Whether verification takes the repository lock; see
    /// [`crate::RepositoryLockMode::AssumeNoConcurrentWriters`] for read-only
    /// repositories and its risk.
    pub lock_mode: crate::RepositoryLockMode,
    /// Cooperative cancellation, checked before each checksum read. A
    /// cancelled verification releases the lock and fails with
    /// [`BackupError::Cancelled`], or with [`BackupError::LockNotReleased`]
    /// wrapping it if the release fails.
    pub cancellation: BackupCancellation,
}

impl Default for VerificationOptions {
    fn default() -> Self {
        Self {
            blob_concurrency: DEFAULT_OBJECT_CONCURRENCY,
            lock: RepositoryLockOptions::default(),
            lock_mode: crate::RepositoryLockMode::default(),
            cancellation: BackupCancellation::default(),
        }
    }
}

/// Authenticates a manifest with the repository's host key, then verifies all
/// referenced payload checksums.
///
/// It holds the repository lock while reading, so a concurrent prune, snapshot
/// deletion or compaction cannot remove the blobs it verifies; it fails with
/// [`BackupError::RepositoryLocked`] while another operation holds the lock.
/// Objects larger than [`crate::BackupCapacityLimits::object_bytes`] fail
/// with [`BackupError::CapacityExceeded`], as object restore would.
/// A key configured with
/// [`crate::ManifestAuthenticator::with_object_size_limits_for_key`] adds a
/// per-object ceiling from the authenticated manifest.
///
/// # Errors
///
/// Returns [`BackupError::ManifestAuthenticationRequired`] if the repository
/// has no authenticator, an error from [`verify_manifest_authenticity`], or
/// another [`BackupError`] if a referenced blob is missing or a payload
/// checksum does not match.
pub async fn verify_manifest_and_objects(
    repository: &dyn BackupRepository,
    manifest: &BackupSnapshotManifest,
) -> Result<(), BackupError> {
    verify_manifest_and_objects_with_options(repository, manifest, &VerificationOptions::default())
        .await
}

/// Authenticates a manifest and verifies payload checksums with explicit
/// options.
///
/// # Errors
///
/// Returns [`BackupError::ManifestAuthenticationRequired`] if the repository
/// has no authenticator, an error from [`verify_manifest_authenticity`], or
/// another [`BackupError`] if a referenced blob is missing or a payload
/// checksum does not match.
pub async fn verify_manifest_and_objects_with_options(
    repository: &dyn BackupRepository,
    manifest: &BackupSnapshotManifest,
    options: &VerificationOptions,
) -> Result<(), BackupError> {
    required_authenticator(repository)?;
    if options.lock_mode == crate::RepositoryLockMode::AssumeNoConcurrentWriters {
        return verify_manifest_and_objects_unlocked(repository, manifest, options).await;
    }
    let lock = RepositoryLock::acquire_for(repository, &options.lock, "verify").await?;
    let result = verify_manifest_and_objects_unlocked(repository, manifest, options).await;
    lock.finish(result, |()| None).await
}

/// [`verify_manifest_and_objects_with_options`] for callers that already
/// hold the repository lock.
pub(crate) async fn verify_manifest_and_objects_unlocked(
    repository: &dyn BackupRepository,
    manifest: &BackupSnapshotManifest,
    options: &VerificationOptions,
) -> Result<(), BackupError> {
    let authenticator = required_authenticator(repository)?;
    verify_manifest_authenticity(authenticator, manifest)?;
    crate::manifest::verify_repository_binding(repository, manifest).await?;
    verify_object_checksums_unlocked(
        repository,
        manifest,
        options,
        authenticator.enforces_object_sizes(manifest),
    )
    .await
}

/// Verifies object, table, and change payload checksums in a manifest.
///
/// This checks stored bytes against the manifest's digests only. It does not
/// authenticate the manifest; use [`verify_manifest_and_objects`] for that.
/// Like that function, it holds the repository lock while reading.
///
/// # Errors
///
/// Returns [`BackupError`] if any referenced blob is missing or its checksum
/// does not match the manifest entry.
pub async fn verify_object_checksums(
    repository: &dyn BackupRepository,
    manifest: &BackupSnapshotManifest,
) -> Result<(), BackupError> {
    verify_object_checksums_with_options(repository, manifest, &VerificationOptions::default())
        .await
}

/// Verifies object, table, and change payload checksums with explicit options.
///
/// # Errors
///
/// Returns [`BackupError`] if any referenced blob is missing or its checksum
/// does not match the manifest entry.
pub async fn verify_object_checksums_with_options(
    repository: &dyn BackupRepository,
    manifest: &BackupSnapshotManifest,
    options: &VerificationOptions,
) -> Result<(), BackupError> {
    if options.lock_mode == crate::RepositoryLockMode::AssumeNoConcurrentWriters {
        return verify_object_checksums_unlocked(repository, manifest, options, false).await;
    }
    let lock = RepositoryLock::acquire_for(repository, &options.lock, "verify").await?;
    let result = verify_object_checksums_unlocked(repository, manifest, options, false).await;
    lock.finish(result, |()| None).await
}

struct DeduplicatedObjectCheck {
    content_key: String,
    sha256_hex: String,
    authenticated_size: Option<u64>,
}

/// Deduplicates object entries by `content_key`, checking every enforcing
/// entry's declared size against `object_limit` and retaining the strictest
/// authenticated ceiling per unique `content_key`.
pub(crate) fn deduplicate_object_checks<'a>(
    entries: impl IntoIterator<Item = (&'a crate::ObjectBackupEntry, bool)>,
    object_limit: BackupByteLimit,
) -> Result<Vec<(String, String, ObjectReadBounds)>, BackupError> {
    let mut checks = Vec::<DeduplicatedObjectCheck>::new();
    let mut index_by_key = HashMap::<String, usize>::new();
    for (object, enforce_sizes) in entries {
        let authenticated_size = enforce_sizes.then_some(object.size_bytes);
        if let Some(size) = authenticated_size {
            object_limit.check(size)?;
        }
        if let Some(&position) = index_by_key.get(&object.content_key) {
            let existing = &mut checks[position];
            existing.authenticated_size = match (existing.authenticated_size, authenticated_size) {
                (Some(current), Some(candidate)) => Some(current.min(candidate)),
                (Some(size), None) | (None, Some(size)) => Some(size),
                (None, None) => None,
            };
        } else {
            index_by_key.insert(object.content_key.clone(), checks.len());
            checks.push(DeduplicatedObjectCheck {
                content_key: object.content_key.clone(),
                sha256_hex: object.sha256_hex.clone(),
                authenticated_size,
            });
        }
    }
    checks
        .into_iter()
        .map(|check| {
            let bounds = ObjectReadBounds::new(object_limit, check.authenticated_size)?;
            Ok((check.content_key, check.sha256_hex, bounds))
        })
        .collect()
}

/// Verifies every unique object across a manifest chain once with bounded
/// concurrency, returning observed sizes keyed by `content_key`.
pub(crate) async fn verify_chain_objects_unlocked(
    repository: &dyn BackupRepository,
    chain: &[BackupSnapshotManifest],
    authenticator: &ManifestAuthenticator,
    concurrency: usize,
    cancellation: &BackupCancellation,
) -> Result<HashMap<String, u64>, BackupError> {
    verify_chain_objects_with_manifest_id_unlocked(
        repository,
        chain,
        authenticator,
        concurrency,
        cancellation,
    )
    .await
    .map_err(|(_, error)| error)
}

/// Like [`verify_chain_objects_unlocked`], also reporting the first manifest id
/// in `chain` that referenced a failing object.
pub(crate) async fn verify_chain_objects_with_manifest_id_unlocked(
    repository: &dyn BackupRepository,
    chain: &[BackupSnapshotManifest],
    authenticator: &ManifestAuthenticator,
    concurrency: usize,
    cancellation: &BackupCancellation,
) -> Result<HashMap<String, u64>, (Option<Uuid>, BackupError)> {
    cancellation.check().map_err(|error| (None, error))?;
    let concurrency = concurrency.max(1);
    let object_limit = repository.capacity_limits().object_bytes;

    struct ChainObjectCheck {
        manifest_id: Uuid,
        content_key: String,
        sha256_hex: String,
        authenticated_size: Option<u64>,
    }

    let mut checks = Vec::<ChainObjectCheck>::new();
    let mut index_by_key = HashMap::<String, usize>::new();
    for manifest in chain {
        let enforce = authenticator.enforces_object_sizes(manifest);
        for object in &manifest.objects {
            let authenticated_size = enforce.then_some(object.size_bytes);
            if let Some(size) = authenticated_size {
                object_limit
                    .check(size)
                    .map_err(|error| (Some(manifest.snapshot_id), error))?;
            }
            if let Some(&position) = index_by_key.get(&object.content_key) {
                let existing = &mut checks[position];
                existing.authenticated_size =
                    match (existing.authenticated_size, authenticated_size) {
                        (Some(current), Some(candidate)) => Some(current.min(candidate)),
                        (Some(size), None) | (None, Some(size)) => Some(size),
                        (None, None) => None,
                    };
            } else {
                index_by_key.insert(object.content_key.clone(), checks.len());
                checks.push(ChainObjectCheck {
                    manifest_id: manifest.snapshot_id,
                    content_key: object.content_key.clone(),
                    sha256_hex: object.sha256_hex.clone(),
                    authenticated_size,
                });
            }
        }
    }

    let bounded_checks = checks
        .into_iter()
        .map(|check| {
            let bounds = ObjectReadBounds::new(object_limit, check.authenticated_size)
                .map_err(|error| (Some(check.manifest_id), error))?;
            Ok((
                check.manifest_id,
                check.content_key,
                check.sha256_hex,
                bounds,
            ))
        })
        .collect::<Result<Vec<_>, (Option<Uuid>, BackupError)>>()?;

    let verified = stream::iter(bounded_checks)
        .map(|(manifest_id, content_key, sha256, bounds)| async move {
            cancellation
                .check()
                .map_err(|error| (Some(manifest_id), error))?;
            let size = bounds
                .verify_checksum(repository, content_key.clone(), sha256)
                .await
                .map_err(|error| (Some(manifest_id), error))?;
            Ok::<_, (Option<Uuid>, BackupError)>((content_key, size))
        })
        .buffer_unordered(concurrency)
        .try_collect::<HashMap<String, u64>>()
        .await?;
    Ok(verified)
}

/// Verifies every table and change payload across a manifest chain (streaming
/// SHA-256 and stored-size limit, without decompression or JSON decoding).
pub(crate) async fn verify_chain_database_payloads_unlocked(
    repository: &dyn BackupRepository,
    chain: &[BackupSnapshotManifest],
    concurrency: usize,
    cancellation: &BackupCancellation,
) -> Result<(), (Option<Uuid>, BackupError)> {
    cancellation.check().map_err(|error| (None, error))?;
    let concurrency = concurrency.max(1);
    let payload_limit = repository.capacity_limits().buffered_bytes;
    let mut entry_checks = Vec::new();
    for manifest in chain {
        for entry in manifest
            .database
            .tables
            .iter()
            .chain(manifest.database.changes.iter())
        {
            entry_checks.push((
                manifest.snapshot_id,
                entry.content_key.clone(),
                entry.sha256_hex.clone(),
            ));
        }
    }
    stream::iter(entry_checks)
        .map(|(manifest_id, content_key, sha256)| async move {
            cancellation
                .check()
                .map_err(|error| (Some(manifest_id), error))?;
            verify_blob_checksum(repository, content_key, sha256, payload_limit)
                .await
                .map_err(|error| (Some(manifest_id), error))?;
            Ok::<(), (Option<Uuid>, BackupError)>(())
        })
        .buffer_unordered(concurrency)
        .try_collect::<Vec<_>>()
        .await?;
    Ok(())
}

async fn verify_object_checksums_unlocked(
    repository: &dyn BackupRepository,
    manifest: &BackupSnapshotManifest,
    options: &VerificationOptions,
    enforce_object_sizes: bool,
) -> Result<(), BackupError> {
    crate::validate_manifest_entries(manifest)?;
    options.cancellation.check()?;
    let concurrency = options.blob_concurrency.max(1);
    let limits = repository.capacity_limits();
    let object_limit = limits.object_bytes;
    let payload_limit = limits.buffered_bytes;
    let cancellation = &options.cancellation;

    // Owned entries keep the streams free of higher-ranked borrows, which
    // otherwise break `Send` future inference in async resolvers that await
    // this function. Deduplicate identical content keys within the manifest.
    let object_checks = deduplicate_object_checks(
        manifest
            .objects
            .iter()
            .map(|object| (object, enforce_object_sizes)),
        object_limit,
    )?;
    stream::iter(object_checks)
        .map(|(content_key, sha256, bounds)| async move {
            // Reads only: dropping an in-flight read on cancellation is harmless.
            cancellation.check()?;
            bounds
                .verify_checksum(repository, content_key, sha256)
                .await
        })
        .buffer_unordered(concurrency)
        .try_collect::<Vec<_>>()
        .await?;

    let mut entry_checks =
        Vec::with_capacity(manifest.database.tables.len() + manifest.database.changes.len());
    for entry in manifest
        .database
        .tables
        .iter()
        .chain(manifest.database.changes.iter())
    {
        entry_checks.push((entry.content_key.clone(), entry.sha256_hex.clone()));
    }
    stream::iter(entry_checks)
        .map(|(content_key, sha256)| async move {
            cancellation.check()?;
            verify_blob_checksum(repository, content_key, sha256, payload_limit).await
        })
        .buffer_unordered(concurrency)
        .try_collect::<Vec<_>>()
        .await?;

    Ok(())
}

/// The repository limit and the optional additional ceiling from a verified seal.
#[derive(Clone, Copy)]
pub(crate) struct ObjectReadBounds {
    pub(crate) limit: BackupByteLimit,
    authenticated_size: Option<u64>,
}

impl ObjectReadBounds {
    pub(crate) fn new(
        limit: BackupByteLimit,
        authenticated_size: Option<u64>,
    ) -> Result<Self, BackupError> {
        let limit = if let Some(size) = authenticated_size {
            limit.check(size)?;
            BackupByteLimit::Bytes(size)
        } else {
            limit
        };
        Ok(Self {
            limit,
            authenticated_size,
        })
    }

    pub(crate) async fn open(
        self,
        repository: &dyn BackupRepository,
        key: &str,
    ) -> Result<StorageByteStream, BackupError> {
        let source = repository.get_blob_stream(key).await?;
        let Some(size) = self.authenticated_size else {
            return Ok(source);
        };
        if let Some(hint) = source.size_hint() {
            self.limit.check(hint)?;
        }
        // Consumers reject any chunk that crosses the ceiling before hashing
        // or forwarding it. An exact boundary never needs another source poll.
        let bounded = stream::unfold(
            (source.into_inner(), 0_u64),
            move |(mut inner, seen)| async move {
                if seen >= size {
                    return None;
                }
                let chunk = inner.next().await?;
                let len = chunk.as_ref().map_or(0, |bytes| bytes.len() as u64);
                Some((chunk, (inner, seen.saturating_add(len))))
            },
        );
        Ok(StorageByteStream::new(Box::pin(bounded)))
    }

    pub(crate) async fn verify_checksum(
        self,
        repository: &dyn BackupRepository,
        key: String,
        sha256: String,
    ) -> Result<u64, BackupError> {
        let body = self.open(repository, &key).await?;
        verify_stream_checksum(body, key, sha256, self.limit).await
    }
}

pub(crate) async fn verify_blob_checksum(
    repository: &dyn BackupRepository,
    content_key: String,
    expected_sha256_hex: String,
    limit: BackupByteLimit,
) -> Result<u64, BackupError> {
    let body = repository.get_blob_stream(&content_key).await?;
    verify_stream_checksum(body, content_key, expected_sha256_hex, limit).await
}

async fn verify_stream_checksum(
    body: StorageByteStream,
    content_key: String,
    expected_sha256_hex: String,
    limit: BackupByteLimit,
) -> Result<u64, BackupError> {
    if let Some(hint) = body.size_hint() {
        limit.check(hint)?;
    }
    let mut body = body.into_inner();
    let mut hasher = Sha256::new();
    let mut size = 0_u64;
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        size = size
            .checked_add(chunk.len() as u64)
            .ok_or(BackupError::CapacityExceeded {
                limit_bytes: u64::MAX,
            })?;
        limit.check(size)?;
        hasher.update(&chunk);
    }
    let actual = format!("{:x}", hasher.finalize());
    if actual != expected_sha256_hex {
        return Err(BackupError::ChecksumMismatch {
            key: content_key,
            expected: expected_sha256_hex,
            actual,
        });
    }

    Ok(size)
}
