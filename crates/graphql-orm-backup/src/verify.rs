use crate::{
    BackupByteLimit, BackupError, BackupRepository, BackupSnapshotManifest,
    DEFAULT_OBJECT_CONCURRENCY, RepositoryLock, RepositoryLockOptions,
    manifest::required_authenticator, verify_manifest_authenticity,
};
use futures::{StreamExt, TryStreamExt, stream};
use graphql_orm_storage::StorageByteStream;
use sha2::{Digest, Sha256};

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
    pub cancellation: crate::BackupCancellation,
}

impl Default for VerificationOptions {
    fn default() -> Self {
        Self {
            blob_concurrency: DEFAULT_OBJECT_CONCURRENCY,
            lock: RepositoryLockOptions::default(),
            lock_mode: crate::RepositoryLockMode::default(),
            cancellation: crate::BackupCancellation::default(),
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
/// Authenticated format-3 manifests also cap each object read at its recorded
/// `size_bytes` by default unless the sealing key opted out through
/// [`crate::ManifestAuthenticator::without_object_size_limits_for_key`].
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

    // Owned entries keep the streams free of higher-ranked
    // borrows, which otherwise break `Send` future inference in async
    // resolvers that await this function.
    let mut object_checks = Vec::with_capacity(manifest.objects.len());
    for object in &manifest.objects {
        object_checks.push((
            object.content_key.clone(),
            object.sha256_hex.clone(),
            enforce_object_sizes.then_some(object.size_bytes),
        ));
    }
    stream::iter(object_checks)
        .map(|(content_key, sha256, authenticated_size)| async move {
            // Reads only: dropping an in-flight read on cancellation is harmless.
            cancellation.check()?;
            let bounds = ObjectReadBounds::new(object_limit, authenticated_size)?;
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
        if let Some(hint) = source.size_hint() {
            self.limit.check(hint)?;
        }
        let Some(size) = self.authenticated_size else {
            return Ok(source);
        };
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
