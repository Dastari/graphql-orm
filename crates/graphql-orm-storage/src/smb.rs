//! Native SMB2/SMB3 blob storage.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use secrecy::{ExposeSecret, SecretString};
use smb::{
    Client, ClientConfig, ConnectionConfig, CreateOptions, Dialect, DirAccessMask, Directory, File,
    FileAccessMask, FileAttributes, FileBasicInformation, FileCreateArgs,
    FileDispositionInformation, FileFullDirectoryInformation, FileLinkInformation,
    FileRenameInformation, FileStandardInformation, GetLen, Resource, ShareAccessFlags, Status,
    UncPath, connection::EncryptionMode,
};
use smb_dtyp::binrw_util::sized_wide_string::SizedWideString;
use time::OffsetDateTime;
use tokio::sync::{Mutex, OwnedSemaphorePermit, RwLock, Semaphore};
use uuid::Uuid;

use crate::{
    BlobBody, BlobListPage, BlobMetadata, BlobPutOptions, BlobStore, BlobWriteOutcome,
    StorageBackend, StorageByteStream, StorageError, StorageProviderErrorKind,
    key::{TEMP_SUFFIX, is_canonical_uuid, is_temp_file_name, temp_file_name},
    validate_blob_key, validate_canonical_blob_key, validate_portable_blob_key,
};

const DEFAULT_PORT: u16 = 445;
const DEFAULT_TRANSFER_CONCURRENCY: usize = 8;
const DEFAULT_DIRECTORY_CACHE_CAPACITY: usize = 4_096;
/// Default deepest directory nesting a listing descends below the root.
const DEFAULT_MAX_LISTING_DEPTH: usize = 64;
/// Default most directory entries (files and directories) one listing enumerates.
const DEFAULT_MAX_LISTING_ENTRIES: usize = 1_000_000;
/// Default overall deadline for one complete listing.
const DEFAULT_LISTING_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// Default most bytes of names and paths one listing may accumulate.
const DEFAULT_MAX_LISTING_BYTES: usize = 256 * 1024 * 1024;
/// Longest name component, in UTF-16 code units (MS-FSCC 2.1.5.2).
const MAX_NAME_UTF16_UNITS: usize = 255;
/// Longest blob key, in UTF-8 bytes, this backend writes or lists.
const MAX_KEY_BYTES: usize = 4_096;
/// Bytes a temporary upload key may add to a target key: `/` plus
/// `.<uuid>.uploading` replaces at least one byte of the target name.
const TEMP_KEY_EXTRA_BYTES: usize = 48;
/// Bytes charged per retained name or path, beyond its text, for its
/// allocation and container slot.
const LISTED_PATH_OVERHEAD: usize = 64;
/// Most pages one continuation chain of `list_blobs_page` may return.
const MAX_LISTING_PAGES: u64 = 1_024;
/// Shortest age [`SmbStorageBackend::sweep_temp_files`] accepts, so that a
/// small clock difference with the server cannot make an upload in progress
/// look stale.
const MIN_TEMP_SWEEP_AGE: Duration = Duration::from_secs(60 * 60);
/// Prefix of this backend's continuation tokens.
const CONTINUATION_PREFIX: &str = "smb1:";
// As with writes, bound the memory and credit demand of an individual request.
const READ_REQUEST_CAP: u32 = 1024 * 1024;
// SMB2 MaxWriteSize is the maximum WRITE payload and excludes SMB framing,
// signing, and encryption overhead. Limit smb-rs requests to one MiB anyway,
// and align larger payloads to the 64-KiB SMB2 credit unit. This is deliberately
// conservative for servers and transports that advertise multi-credit writes
// but reject large signed or encrypted frames in practice.
const CONSERVATIVE_WRITE_REQUEST_CAP: usize = 1024 * 1024;
const SMB2_CREDIT_UNIT: usize = 64 * 1024;
const WRITE_PROGRESS_INTERVAL: u64 = 64 * 1024 * 1024;
/// Bound how long a dropped mid-pipeline upload waits to close its handle on a
/// connection that is already being replaced because dropped WRITE futures may
/// have exhausted its credits.
const CANCELLED_PIPELINE_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

struct ConnectedClient {
    client: Arc<Client>,
    generation: u64,
    properties: SmbConnectionProperties,
}

struct DirectoryCacheState {
    known: HashSet<String>,
    insertion_order: VecDeque<String>,
    gates: HashMap<String, Weak<Semaphore>>,
}

struct DirectoryCache {
    capacity: usize,
    gate_capacity: usize,
    state: Mutex<DirectoryCacheState>,
}

impl DirectoryCache {
    fn new(capacity: usize, max_concurrency: usize) -> Self {
        Self {
            capacity,
            gate_capacity: capacity.max(max_concurrency),
            state: Mutex::new(DirectoryCacheState {
                known: HashSet::with_capacity(capacity),
                insertion_order: VecDeque::with_capacity(capacity),
                gates: HashMap::new(),
            }),
        }
    }

    async fn contains(&self, path: &str) -> bool {
        self.state.lock().await.known.contains(path)
    }

    async fn insert(&self, path: String) {
        let mut state = self.state.lock().await;
        if !state.known.insert(path.clone()) {
            return;
        }
        state.insertion_order.push_back(path);
        while state.known.len() > self.capacity {
            if let Some(expired) = state.insertion_order.pop_front() {
                state.known.remove(&expired);
            }
        }
    }

    async fn clear(&self) {
        let mut state = self.state.lock().await;
        state.known.clear();
        state.insertion_order.clear();
    }

    async fn len(&self) -> usize {
        self.state.lock().await.known.len()
    }

    async fn gate(&self, path: &str) -> (Arc<Semaphore>, bool) {
        let mut state = self.state.lock().await;
        state.gates.retain(|_, gate| gate.strong_count() > 0);
        if let Some(gate) = state.gates.get(path).and_then(Weak::upgrade) {
            let busy = gate.available_permits() == 0;
            return (gate, busy);
        }

        let gate = Arc::new(Semaphore::new(1));
        if state.gates.len() < self.gate_capacity {
            state.gates.insert(path.to_string(), Arc::downgrade(&gate));
        }
        (gate, false)
    }
}

struct SmbStorageBackendInner {
    config: Arc<SmbStorageConfig>,
    /// Server GUID pinned by the first connection; reconnects must match it.
    server_guid: Uuid,
    client: RwLock<ConnectedClient>,
    reconnect_gate: Semaphore,
    transfer_limit: Arc<Semaphore>,
    directories: DirectoryCache,
    diagnostics: SmbDiagnosticCounters,
}

/// Native SMB2/SMB3 [`BlobStore`] implementation.
#[derive(Clone)]
pub struct SmbStorageBackend {
    inner: Arc<SmbStorageBackendInner>,
    /// Whether new writes must use canonical keys; see
    /// [`SmbStorageBackend::with_canonical_keys`].
    canonical_keys: bool,
}

impl fmt::Debug for SmbStorageBackend {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SmbStorageBackend")
            .field("config", &self.inner.config)
            .field("canonical_keys", &self.canonical_keys)
            .finish_non_exhaustive()
    }
}

impl SmbStorageBackend {
    /// Validates the configuration, connects, authenticates, and opens the share.
    ///
    /// # Errors
    ///
    /// Returns a structured [`StorageError`] for validation, connectivity,
    /// authentication, security negotiation, or share failures.
    pub async fn connect(config: SmbStorageConfig) -> Result<Self, StorageError> {
        config.validate()?;
        let transfer_concurrency = config.max_transfer_concurrency;
        let config = Arc::new(config);
        let client = connect_client(&config, 0, config.expected_server_guid).await?;
        tracing::info!(
            target: "graphql_orm_storage::smb",
            event = "connected",
            generation = client.generation,
            server_guid = %client.properties.server_guid,
            dialect = ?client.properties.negotiated_dialect,
            signing_active = client.properties.signing_active,
            encryption_active = client.properties.encryption_active,
            max_read_size = client.properties.max_read_size,
            max_write_size = client.properties.max_write_size,
            max_transact_size = client.properties.max_transact_size,
            write_request_payload_limit = client.properties.write_request_payload_limit,
        );
        Ok(Self {
            inner: Arc::new(SmbStorageBackendInner {
                config,
                server_guid: client.properties.server_guid,
                client: RwLock::new(client),
                reconnect_gate: Semaphore::new(1),
                transfer_limit: Arc::new(Semaphore::new(transfer_concurrency)),
                directories: DirectoryCache::new(
                    DEFAULT_DIRECTORY_CACHE_CAPACITY,
                    transfer_concurrency,
                ),
                diagnostics: SmbDiagnosticCounters::default(),
            }),
            canonical_keys: false,
        })
    }

    /// Refuses new writes whose key [`validate_canonical_blob_key`] refuses;
    /// off by default.
    ///
    /// SMB servers usually compare names without regard to case, and some
    /// also without regard to Unicode normalisation, so two keys that differ
    /// only in case or normalisation name the same file and one write
    /// silently replaces the other. Canonical keys are lowercase ASCII and
    /// portable, so no two distinct canonical keys can alias. The mode also
    /// applies [`SmbStorageConfig::portable_keys`] to the written path, root
    /// prefix included; the root prefix itself need not be canonical, since
    /// every key shares it.
    ///
    /// It applies to new writes only, [`BlobStore::put_blob`] and
    /// [`BlobStore::put_blob_if_not_exists`] (and so the destination of
    /// [`BlobStore::copy_blob`]), which fail with
    /// [`StorageError::InvalidStorageKey`] before any request. Reads, deletes
    /// and listings keep the ordinary validation, so objects written before
    /// the mode was enabled stay listed, readable and deletable. Every clone
    /// of the returned backend keeps the mode; clones made before this call
    /// do not.
    ///
    /// [`validate_canonical_blob_key`]: crate::validate_canonical_blob_key
    #[must_use]
    pub fn with_canonical_keys(mut self, enabled: bool) -> Self {
        self.canonical_keys = enabled;
        self
    }

    /// Returns redaction-safe counters for transfer progress and provider health.
    pub async fn diagnostics(&self) -> SmbBackendDiagnostics {
        let client = self.inner.client.read().await;
        let connection_generation = client.generation;
        let write_request_payload_limit = client.properties.write_request_payload_limit;
        drop(client);
        SmbBackendDiagnostics {
            connection_generation,
            write_request_payload_limit,
            active_uploads: self
                .inner
                .diagnostics
                .active_uploads
                .load(Ordering::Relaxed),
            uploads_started: self
                .inner
                .diagnostics
                .uploads_started
                .load(Ordering::Relaxed),
            uploads_completed: self
                .inner
                .diagnostics
                .uploads_completed
                .load(Ordering::Relaxed),
            uploads_failed: self
                .inner
                .diagnostics
                .uploads_failed
                .load(Ordering::Relaxed),
            bytes_uploaded: self
                .inner
                .diagnostics
                .bytes_uploaded
                .load(Ordering::Relaxed),
            write_requests: self
                .inner
                .diagnostics
                .write_requests
                .load(Ordering::Relaxed),
            partial_write_responses: self
                .inner
                .diagnostics
                .partial_write_responses
                .load(Ordering::Relaxed),
            bytes_downloaded: self
                .inner
                .diagnostics
                .bytes_downloaded
                .load(Ordering::Relaxed),
            read_requests: self.inner.diagnostics.read_requests.load(Ordering::Relaxed),
            reconnects: self.inner.diagnostics.reconnects.load(Ordering::Relaxed),
            directory_cache_entries: self.inner.directories.len().await,
            directory_cache_hits: self
                .inner
                .diagnostics
                .directory_cache_hits
                .load(Ordering::Relaxed),
            directory_cache_misses: self
                .inner
                .diagnostics
                .directory_cache_misses
                .load(Ordering::Relaxed),
            directory_create_requests: self
                .inner
                .diagnostics
                .directory_create_requests
                .load(Ordering::Relaxed),
            directory_coalesced_waits: self
                .inner
                .diagnostics
                .directory_coalesced_waits
                .load(Ordering::Relaxed),
        }
    }

    /// Performs a destructive random-file round trip and returns safe diagnostics.
    ///
    /// # Errors
    ///
    /// Returns a structured, redaction-safe error if any probe stage fails.
    pub async fn probe(
        config: SmbStorageConfig,
        options: SmbProbeOptions,
    ) -> Result<SmbProbeResult, StorageError> {
        let backend = Self::connect(config).await?;
        if options.create_prefix {
            backend.ensure_root_prefix().await?;
        }
        let prefix_readable = backend.list_blobs("").await.is_ok();
        let key = format!(".graphql-orm-probe-{}", Uuid::new_v4());
        let expected = Bytes::copy_from_slice(Uuid::new_v4().as_bytes());
        backend
            .put_blob(
                &key,
                StorageByteStream::from_bytes(expected.clone()),
                BlobPutOptions::default(),
            )
            .await?;
        let loaded = backend.get_blob(&key).await?;
        // Read no more than was written, whatever size the server declares.
        let actual = match loaded.metadata.and_then(|metadata| metadata.size_bytes) {
            Some(size) if size == expected.len() as u64 => {
                collect_bounded(loaded.body, expected.len()).await
            }
            _ => Err(probe_mismatch()),
        };
        let actual = match actual {
            Ok(actual) => actual,
            Err(error) => {
                // Best-effort cleanup preserves the probe failure.
                let _ = backend.delete_blob(&key).await;
                return Err(error);
            }
        };
        if actual != expected {
            // Best-effort cleanup preserves the probe failure.
            let _ = backend.delete_blob(&key).await;
            return Err(probe_mismatch());
        }
        backend.delete_blob(&key).await?;

        let snapshot = backend.client_snapshot().await;
        let info = snapshot.properties;

        Ok(SmbProbeResult {
            negotiated_dialect: info.negotiated_dialect,
            signing_active: info.signing_active,
            encryption_active: info.encryption_active,
            server_reachable: true,
            share_reachable: true,
            prefix_readable,
            prefix_writable: true,
            max_read_size: info.max_read_size,
            max_write_size: info.max_write_size,
            max_transact_size: info.max_transact_size,
            write_request_payload_limit: info.write_request_payload_limit,
            server_guid: info.server_guid,
        })
    }

    /// Streams the blob at `key`, or the part of it in `range`, clamped to
    /// its size, reading from the range's start offset on the server.
    async fn read_blob(
        &self,
        key: &str,
        range: Option<std::ops::Range<u64>>,
    ) -> Result<BlobBody, StorageError> {
        validate_blob_key(key)?;
        let (file, generation, properties, last_modified) = self
            .open_file_with_facts(key, FileAccessMask::new().with_generic_read(true))
            .await?;
        let size = file
            .get_len()
            .await
            .map_err(|error| map_smb_error("open", error))?;
        let request_limit = read_request_limit(properties.max_read_size)?;
        let (start, end) = range.map_or((0, size), |range| {
            (range.start.min(size), range.end.min(size))
        });
        let operation_timeout = self.inner.config.operation_timeout;
        let stream_key = key.to_string();
        let backend = self.clone();
        let body = stream::try_unfold(
            (Some(file), start, end, stream_key.clone()),
            move |(file, offset, size, key)| {
                let backend = backend.clone();
                async move {
                    let Some(file) = file else {
                        return Ok(None);
                    };
                    if offset >= size {
                        let close =
                            match tokio::time::timeout(operation_timeout, file.close()).await {
                                Ok(result) => result.map_err(|error| map_smb_error("close", error)),
                                Err(_) => Err(remote_error(
                                    StorageProviderErrorKind::Timeout,
                                    "close",
                                    "operation timed out",
                                    true,
                                )),
                            };
                        if let Err(error) = &close
                            && error.is_retryable()
                        {
                            backend.recover_connection(generation).await;
                        }
                        close?;
                        return Ok(None);
                    }
                    // The request limit is capped to fit into usize.
                    let chunk_len = (size - offset).min(u64::from(request_limit)) as usize;
                    let mut buffer = vec![0_u8; chunk_len];
                    // Held for this READ only: a consumer that stops polling
                    // the stream holds the open handle but no permit.
                    let permit = backend.transfer_permit().await?;
                    let read = match tokio::time::timeout(
                        operation_timeout,
                        file.read_block(&mut buffer, offset, None, false),
                    )
                    .await
                    {
                        Ok(result) => result.map_err(|error| map_io_error("read", error)),
                        Err(_) => Err(remote_error(
                            StorageProviderErrorKind::Timeout,
                            "read",
                            "operation timed out",
                            true,
                        )),
                    };
                    drop(permit);
                    let read = match read {
                        Ok(read) => read,
                        Err(error) => {
                            if error.is_retryable() {
                                backend.recover_connection(generation).await;
                            }
                            return Err(error);
                        }
                    };
                    if read > 0 {
                        let diagnostics = &backend.inner.diagnostics;
                        diagnostics.read_requests.fetch_add(1, Ordering::Relaxed);
                        diagnostics
                            .bytes_downloaded
                            .fetch_add(u64::try_from(read).unwrap_or(u64::MAX), Ordering::Relaxed);
                    }
                    if read == 0 {
                        return Err(remote_error(
                            StorageProviderErrorKind::Protocol,
                            "read",
                            "unexpected end of remote file",
                            false,
                        ));
                    }
                    buffer.truncate(read);
                    let next = offset
                        .checked_add(u64::try_from(read).map_err(|_| {
                            remote_error(
                                StorageProviderErrorKind::Protocol,
                                "read",
                                "read count exceeded the supported range",
                                false,
                            )
                        })?)
                        .ok_or_else(|| {
                            remote_error(
                                StorageProviderErrorKind::Protocol,
                                "read",
                                "remote file offset overflowed",
                                false,
                            )
                        })?;
                    Ok(Some((Bytes::from(buffer), (Some(file), next, size, key))))
                }
            },
        );
        Ok(BlobBody {
            key: stream_key.clone(),
            metadata: Some(BlobMetadata {
                key: stream_key,
                size_bytes: Some(size),
                sha256_hex: None,
                etag: None,
                last_modified,
            }),
            body: StorageByteStream::with_size_hint(Box::pin(body), end - start),
        })
    }

    async fn client_snapshot(&self) -> ConnectedClient {
        let client = self.inner.client.read().await;
        ConnectedClient {
            client: Arc::clone(&client.client),
            generation: client.generation,
            properties: client.properties,
        }
    }

    /// Attempts to restore the connection for later operations while the
    /// failed operation still reports its original result.
    async fn recover_connection(&self, failed_generation: u64) {
        if let Err(error) = self.reconnect_after(failed_generation).await {
            tracing::warn!(
                event = "reconnect_failed",
                error_kind = ?provider_error_kind(&error),
                "SMB connection recovery failed"
            );
        }
    }

    async fn reconnect_after(&self, failed_generation: u64) -> Result<(), StorageError> {
        let _permit = self.inner.reconnect_gate.acquire().await.map_err(|_| {
            remote_error(
                StorageProviderErrorKind::Protocol,
                "reconnect",
                "reconnect coordinator is closed",
                false,
            )
        })?;
        if self.inner.client.read().await.generation != failed_generation {
            return Ok(());
        }

        let delays = [100_u64, 250, 500];
        let mut last_error = None;
        for delay in delays {
            let jitter = u64::from(Uuid::new_v4().as_bytes()[0]) % 75;
            tokio::time::sleep(Duration::from_millis(delay + jitter)).await;
            let generation = failed_generation.saturating_add(1);
            match connect_client(&self.inner.config, generation, Some(self.inner.server_guid)).await
            {
                Ok(client) => {
                    let properties = client.properties;
                    *self.inner.client.write().await = client;
                    self.inner.directories.clear().await;
                    self.inner
                        .diagnostics
                        .reconnects
                        .fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(
                        target: "graphql_orm_storage::smb",
                        event = "reconnected",
                        generation,
                        dialect = ?properties.negotiated_dialect,
                        max_write_size = properties.max_write_size,
                        write_request_payload_limit = properties.write_request_payload_limit,
                    );
                    return Ok(());
                }
                Err(error) => {
                    if !error.is_retryable() {
                        return Err(error);
                    }
                    last_error = Some(error);
                }
            }
        }
        Err(last_error.unwrap_or_else(|| {
            remote_error(
                StorageProviderErrorKind::ConnectionLost,
                "reconnect",
                "reconnect attempts were exhausted",
                true,
            )
        }))
    }

    fn share_path(&self) -> Result<UncPath, StorageError> {
        UncPath::new(&self.inner.config.server)
            .and_then(|path| path.with_share(&self.inner.config.share))
            .map_err(|error| map_smb_error("path", error))
    }

    fn mapped_key(&self, key: &str) -> Result<String, StorageError> {
        map_key(self.inner.config.root_prefix.as_deref(), key)
    }

    /// Applies [`SmbStorageConfig::portable_keys`] to the path a new write
    /// creates for a caller's key, root prefix included, and
    /// [`SmbStorageBackend::with_canonical_keys`] to the key. Reads, deletes
    /// and listings never apply them, so existing objects stay addressable.
    fn check_write_policy(&self, key: &str) -> Result<(), StorageError> {
        if self.canonical_keys && validate_canonical_blob_key(key).is_err() {
            return Err(StorageError::InvalidStorageKey {
                key: key.to_string(),
            });
        }
        if (self.inner.config.portable_keys || self.canonical_keys)
            && validate_portable_blob_key(&self.mapped_key(key)?).is_err()
        {
            return Err(StorageError::InvalidStorageKey {
                key: key.to_string(),
            });
        }
        Ok(())
    }

    fn remote_path(&self, key: &str) -> Result<UncPath, StorageError> {
        Ok(self.share_path()?.with_path(&self.mapped_key(key)?))
    }

    async fn ensure_root_prefix(&self) -> Result<(), StorageError> {
        if let Some(prefix) = &self.inner.config.root_prefix {
            self.ensure_directories(prefix).await?;
        }
        Ok(())
    }

    async fn ensure_parent_directories(&self, key: &str) -> Result<(), StorageError> {
        let mapped = self.mapped_key(key)?;
        let Some((parent, _)) = mapped.rsplit_once('/') else {
            return Ok(());
        };
        self.ensure_directories(parent).await
    }

    async fn ensure_directories(&self, path: &str) -> Result<(), StorageError> {
        if self.inner.directories.contains(path).await {
            self.inner
                .diagnostics
                .directory_cache_hits
                .fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }

        for pass in 0..2 {
            let mut current = String::new();
            let mut retry_from_root = false;
            for segment in path.split('/') {
                if !current.is_empty() {
                    current.push('/');
                }
                current.push_str(segment);
                match self.ensure_one_directory(&current).await {
                    Ok(()) => {}
                    Err(error) if pass == 0 && is_not_found(&error) => {
                        self.inner.directories.clear().await;
                        retry_from_root = true;
                        break;
                    }
                    Err(error) => return Err(error),
                }
            }
            if !retry_from_root {
                return Ok(());
            }
        }
        Err(remote_error(
            StorageProviderErrorKind::RemotePathNotFound,
            "create_directory",
            "parent directory disappeared while it was being created",
            false,
        ))
    }

    async fn ensure_one_directory(&self, path: &str) -> Result<(), StorageError> {
        if self.inner.directories.contains(path).await {
            self.inner
                .diagnostics
                .directory_cache_hits
                .fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        self.inner
            .diagnostics
            .directory_cache_misses
            .fetch_add(1, Ordering::Relaxed);

        let (gate, busy) = self.inner.directories.gate(path).await;
        if busy {
            self.inner
                .diagnostics
                .directory_coalesced_waits
                .fetch_add(1, Ordering::Relaxed);
        }
        let _permit = gate.acquire_owned().await.map_err(|_| {
            remote_error(
                StorageProviderErrorKind::Protocol,
                "create_directory",
                "directory coordinator is closed",
                false,
            )
        })?;
        if self.inner.directories.contains(path).await {
            self.inner
                .diagnostics
                .directory_cache_hits
                .fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }

        let target = self.share_path()?.with_path(path);
        let create = ensure_directory_create_args();
        for attempt in 0..2 {
            let snapshot = self.client_snapshot().await;
            self.inner
                .diagnostics
                .directory_create_requests
                .fetch_add(1, Ordering::Relaxed);
            let result = self
                .with_timeout(
                    "create_directory",
                    snapshot.client.create_file(&target, &create),
                )
                .await;
            match result {
                Ok(Resource::Directory(directory)) => {
                    let basic: Result<FileBasicInformation, _> = self
                        .with_timeout("create_directory", directory.query_info())
                        .await;
                    let close_result = self.with_timeout("close", directory.close()).await;
                    let basic = match basic {
                        Ok(basic) => basic,
                        Err(error) if error.is_retryable() => {
                            self.reconnect_after(snapshot.generation).await?;
                            if attempt == 1 {
                                return Err(error);
                            }
                            continue;
                        }
                        Err(error) => return Err(error),
                    };
                    reject_reparse_point(
                        "create_directory",
                        basic.file_attributes.reparse_point(),
                    )?;
                    if !basic.file_attributes.directory() {
                        return Err(remote_error(
                            StorageProviderErrorKind::Protocol,
                            "create_directory",
                            "remote path is not a directory",
                            false,
                        ));
                    }
                    match close_result {
                        Ok(()) => {
                            self.inner.directories.insert(path.to_string()).await;
                            return Ok(());
                        }
                        Err(error) if error.is_retryable() => {
                            self.reconnect_after(snapshot.generation).await?;
                            if attempt == 1 {
                                return Err(error);
                            }
                        }
                        Err(error) => return Err(error),
                    }
                }
                Ok(other) => {
                    let _ = self.with_timeout("close", close_resource(other)).await;
                    return Err(remote_error(
                        StorageProviderErrorKind::Protocol,
                        "create_directory",
                        "remote path is not a directory",
                        false,
                    ));
                }
                Err(error) if error.is_retryable() => {
                    self.reconnect_after(snapshot.generation).await?;
                    if attempt == 1 {
                        return Err(error);
                    }
                }
                Err(error) => return Err(error),
            }
        }
        unreachable!("directory create loop always returns")
    }

    async fn with_timeout<T>(
        &self,
        operation: &'static str,
        future: impl std::future::Future<Output = smb::Result<T>>,
    ) -> Result<T, StorageError> {
        tokio::time::timeout(self.inner.config.operation_timeout, future)
            .await
            .map_err(|_| {
                remote_error(
                    StorageProviderErrorKind::Timeout,
                    operation,
                    "operation timed out",
                    true,
                )
            })?
            .map_err(|error| map_smb_error(operation, error))
    }

    async fn with_io_timeout<T>(
        &self,
        operation: &'static str,
        future: impl std::future::Future<Output = std::io::Result<T>>,
    ) -> Result<T, StorageError> {
        tokio::time::timeout(self.inner.config.operation_timeout, future)
            .await
            .map_err(|_| {
                remote_error(
                    StorageProviderErrorKind::Timeout,
                    operation,
                    "operation timed out",
                    true,
                )
            })?
            .map_err(|error| map_io_error(operation, error))
    }

    async fn open_file(&self, key: &str, access: FileAccessMask) -> Result<File, StorageError> {
        self.open_file_with_facts(key, access)
            .await
            .map(|(file, _, _, _)| file)
    }

    async fn open_file_with_facts(
        &self,
        key: &str,
        access: FileAccessMask,
    ) -> Result<(File, u64, SmbConnectionProperties, Option<OffsetDateTime>), StorageError> {
        let path = self.remote_path(key)?;
        let args = open_existing_file_args(access);
        let snapshot = self.client_snapshot().await;
        let first = self
            .with_timeout("open", snapshot.client.create_file(&path, &args))
            .await;
        let (resource, snapshot) = match first {
            Ok(resource) => (resource, snapshot),
            Err(error) if error.is_retryable() => {
                self.reconnect_after(snapshot.generation).await?;
                let retry = self.client_snapshot().await;
                let result = self
                    .with_timeout("open", retry.client.create_file(&path, &args))
                    .await;
                if let Err(retry_error) = &result
                    && retry_error.is_retryable()
                {
                    self.recover_connection(retry.generation).await;
                }
                (result?, retry)
            }
            Err(error) => return Err(error),
        };
        match resource {
            Resource::File(file) => {
                let basic: FileBasicInformation =
                    match self.with_timeout("open", file.query_info()).await {
                        Ok(basic) => basic,
                        Err(error) => {
                            // Closing a handle whose attributes could not be verified is best effort.
                            let _ = self.with_timeout("close", file.close()).await;
                            if error.is_retryable() {
                                self.recover_connection(snapshot.generation).await;
                            }
                            return Err(error);
                        }
                    };
                if let Err(error) =
                    reject_reparse_point("open", basic.file_attributes.reparse_point())
                {
                    let _ = self.with_timeout("close", file.close()).await;
                    return Err(error);
                }
                if basic.file_attributes.directory() {
                    let _ = self.with_timeout("close", file.close()).await;
                    return Err(remote_error(
                        StorageProviderErrorKind::Protocol,
                        "open",
                        "remote key is not a file",
                        false,
                    ));
                }
                // Reuse the attributes query required to reject reparse
                // points. File::get_len uses the verified CREATE response.
                let last_modified =
                    file_time(basic.last_write_time.since_epoch()).map(OffsetDateTime::from);
                Ok((
                    file,
                    snapshot.generation,
                    snapshot.properties,
                    last_modified,
                ))
            }
            other => {
                // Closing an unexpected resource is best-effort cleanup.
                let _ = close_resource(other).await;
                Err(remote_error(
                    StorageProviderErrorKind::Protocol,
                    "open",
                    "remote key is not a file",
                    false,
                ))
            }
        }
    }

    /// Writes `body` to the unique temporary key `key`, which the caller then
    /// publishes. Each WRITE request takes a transfer permit while it is in
    /// flight; waiting for the body holds none.
    async fn write_file(
        &self,
        key: &str,
        body: StorageByteStream,
    ) -> Result<(BlobWriteOutcome, WriteCleanupGuard), StorageError> {
        let mut upload = UploadDiagnosticGuard::new(Arc::clone(&self.inner));
        let (file, generation, request_limit) =
            match self.create_write_file(key, &temp_create_args()).await {
                Ok(opened) => opened,
                Err(error) => {
                    let _ = self.remove_file(key).await;
                    return Err(error);
                }
            };
        let mut cleanup = WriteCleanupGuard::new(self.clone(), key.to_string(), file, generation);

        // Delete-on-close makes cancellation safe after CREATE succeeds. The flag
        // is cleared only after the complete stream has been flushed.
        if let Err(error) = self
            .with_timeout(
                "arm_write_cleanup",
                cleanup
                    .file()
                    .set_info(FileDispositionInformation::default()),
            )
            .await
        {
            if error.is_retryable() {
                self.recover_connection(generation).await;
            }
            cleanup.cleanup().await;
            return Err(error);
        }

        tracing::info!(
            target: "graphql_orm_storage::smb",
            event = "upload_started",
            key,
            size_hint = body.size_hint(),
            write_request_payload_limit = request_limit,
        );
        let writer = TimedSmbBlockWriter {
            file: cleanup.file(),
            timeout: self.inner.config.operation_timeout,
            transfer_limit: &self.inner.transfer_limit,
        };
        let pipeline_depth =
            write::WRITE_PIPELINE_DEPTH.min(self.inner.config.max_transfer_concurrency);
        let outcome = match write_stream_to_writer(
            &writer,
            body,
            request_limit,
            pipeline_depth,
            &self.inner.diagnostics,
            Some(key),
            cleanup.cancelled_in_flight(),
        )
        .await
        {
            Ok(outcome) => outcome,
            Err(failure) => {
                if failure.recover_connection {
                    self.recover_connection(generation).await;
                }
                cleanup.cleanup().await;
                tracing::warn!(
                    target: "graphql_orm_storage::smb",
                    event = "upload_failed",
                    key,
                    error_kind = ?provider_error_kind(&failure.error),
                );
                return Err(failure.error);
            }
        };

        if let Err(error) = self.with_io_timeout("flush", cleanup.file().flush()).await {
            if error.is_retryable() {
                self.recover_connection(generation).await;
            }
            cleanup.cleanup().await;
            return Err(error);
        }
        if let Err(error) = self
            .with_timeout(
                "disarm_write_cleanup",
                cleanup.file().set_info(FileDispositionInformation {
                    delete_pending: false.into(),
                }),
            )
            .await
        {
            if error.is_retryable() {
                self.recover_connection(generation).await;
            }
            cleanup.cleanup().await;
            return Err(error);
        }
        upload.complete();
        tracing::info!(
            target: "graphql_orm_storage::smb",
            event = "upload_completed",
            key,
            size_bytes = outcome.size_bytes,
        );
        Ok((outcome, cleanup))
    }

    /// Creates the unique temporary key `key`. Its name is never reused, so
    /// a CREATE whose response was lost may be replayed.
    async fn create_write_file(
        &self,
        key: &str,
        args: &FileCreateArgs,
    ) -> Result<(File, u64, usize), StorageError> {
        for path_attempt in 0..2 {
            self.ensure_parent_directories(key).await?;
            let path = self.remote_path(key)?;
            let snapshot = self.client_snapshot().await;
            let result = self
                .with_timeout("create", snapshot.client.create_file(&path, args))
                .await;
            match result {
                Ok(Resource::File(file)) => {
                    let basic: FileBasicInformation =
                        match self.with_timeout("create", file.query_info()).await {
                            Ok(basic) => basic,
                            Err(error) => {
                                let _ = self.with_timeout("close", file.close()).await;
                                if error.is_retryable() {
                                    self.recover_connection(snapshot.generation).await;
                                }
                                return Err(error);
                            }
                        };
                    if let Err(error) =
                        reject_reparse_point("create", basic.file_attributes.reparse_point())
                    {
                        let _ = self.with_timeout("close", file.close()).await;
                        return Err(error);
                    }
                    if basic.file_attributes.directory() {
                        let _ = self.with_timeout("close", file.close()).await;
                        return Err(remote_error(
                            StorageProviderErrorKind::Protocol,
                            "create",
                            "remote key did not create a file",
                            false,
                        ));
                    }
                    return Ok((
                        file,
                        snapshot.generation,
                        snapshot.properties.write_request_payload_limit,
                    ));
                }
                Ok(other) => {
                    // Closing an unexpected resource is best-effort cleanup.
                    let _ = self.with_timeout("close", close_resource(other)).await;
                    return Err(remote_error(
                        StorageProviderErrorKind::Protocol,
                        "create",
                        "remote key did not create a file",
                        false,
                    ));
                }
                Err(error) if path_attempt == 0 && is_not_found(&error) => {
                    self.inner.directories.clear().await;
                }
                Err(error) if error.is_retryable() => {
                    self.reconnect_after(snapshot.generation).await?;
                    if path_attempt == 0 {
                        continue;
                    }
                    return Err(error);
                }
                Err(error) => return Err(error),
            }
        }
        Err(remote_error(
            StorageProviderErrorKind::RemotePathNotFound,
            "create",
            "parent directory remained unavailable after cache invalidation",
            false,
        ))
    }

    async fn rename_written_file(
        &self,
        upload: &WriteCleanupGuard,
        to: &str,
    ) -> Result<(), StorageError> {
        let destination = self.mapped_key(to)?.replace('/', "\\");
        let result = self
            .with_timeout(
                "rename",
                upload.file().set_info(FileRenameInformation {
                    replace_if_exists: true.into(),
                    root_directory: 0,
                    file_name: SizedWideString::from(destination),
                }),
            )
            .await;
        let close_result = self.with_timeout("close", upload.file().close()).await;
        let combined = result.and(close_result);
        if let Err(error) = &combined
            && error.is_retryable()
        {
            self.recover_connection(upload.generation).await;
        }
        combined
    }

    /// Makes the complete temporary file `temp` also reachable at `key`
    /// with `FileLinkInformation { ReplaceIfExists: FALSE }`. The server
    /// refuses atomically when `key` exists (Samba's `link(2)` fails with
    /// `EEXIST`), with `STATUS_OBJECT_NAME_COLLISION`. Returns the link
    /// request's outcome and the result of closing the handle that sent it;
    /// an error means no link was requested. The request is never replayed.
    async fn link_without_replace(&self, upload: &WriteCleanupGuard, key: &str) -> PublishAttempt {
        let info = link_information(&self.mapped_key(key)?.replace('/', "\\"))?;
        let file = upload.file();
        let linked =
            match tokio::time::timeout(self.inner.config.operation_timeout, file.set_info(info))
                .await
            {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(classify_link_error(error)),
                Err(_) => Err(LinkFailure::Unknown(remote_error(
                    StorageProviderErrorKind::Timeout,
                    "link",
                    "operation timed out",
                    true,
                ))),
            };
        // The write cleared delete-on-close after FLUSH and before linking.
        // Closing this handle cannot remove the published name.
        let closed = self.with_timeout("close", file.close()).await;
        let connection_lost = matches!(&linked, Err(LinkFailure::Unknown(error)) if error.is_retryable())
            || closed.as_ref().is_err_and(StorageError::is_retryable);
        if connection_lost {
            self.recover_connection(upload.generation).await;
        }
        Ok((linked, closed))
    }

    async fn remove_file_once(&self, key: &str) -> Result<(), StorageError> {
        remove_file_without_replay(
            self.open_file(key, FileAccessMask::new().with_delete(true)),
            |file| async move {
                let result = self
                    .with_timeout(
                        "delete",
                        file.set_info(FileDispositionInformation::default()),
                    )
                    .await;
                let close_result = self.with_timeout("close", file.close()).await;
                // Never reconnect and reopen this path after disposition or
                // close may have deleted it. The key may already have a new owner.
                result.and(close_result)
            },
        )
        .await
    }

    async fn remove_file(&self, key: &str) -> Result<(), StorageError> {
        for attempt in 0..2 {
            let file = match self
                .open_file(key, FileAccessMask::new().with_delete(true))
                .await
            {
                Ok(file) => file,
                Err(error) if is_not_found(&error) => return Ok(()),
                Err(error) => return Err(error),
            };
            let generation = self.client_snapshot().await.generation;
            let result = self
                .with_timeout(
                    "delete",
                    file.set_info(FileDispositionInformation::default()),
                )
                .await;
            let close_result = self.with_timeout("close", file.close()).await;
            let combined = result.and(close_result);
            match combined {
                Ok(()) => return Ok(()),
                Err(error) if error.is_retryable() => {
                    self.reconnect_after(generation).await?;
                    if attempt == 1 {
                        return Err(error);
                    }
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// A permit for one READ or WRITE request. Hold it only while that
    /// request is in flight, never while waiting for a caller's body or for
    /// a stream's consumer, so a stalled transfer cannot block others.
    async fn transfer_permit(&self) -> Result<OwnedSemaphorePermit, StorageError> {
        Arc::clone(&self.inner.transfer_limit)
            .acquire_owned()
            .await
            .map_err(|_| transfer_limiter_closed())
    }
}

struct UploadDiagnosticGuard {
    inner: Arc<SmbStorageBackendInner>,
    completed: bool,
}

impl UploadDiagnosticGuard {
    fn new(inner: Arc<SmbStorageBackendInner>) -> Self {
        inner
            .diagnostics
            .active_uploads
            .fetch_add(1, Ordering::Relaxed);
        inner
            .diagnostics
            .uploads_started
            .fetch_add(1, Ordering::Relaxed);
        Self {
            inner,
            completed: false,
        }
    }

    fn complete(&mut self) {
        self.completed = true;
        self.inner
            .diagnostics
            .uploads_completed
            .fetch_add(1, Ordering::Relaxed);
        self.inner
            .diagnostics
            .active_uploads
            .fetch_sub(1, Ordering::Relaxed);
    }
}

impl Drop for UploadDiagnosticGuard {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        self.inner
            .diagnostics
            .uploads_failed
            .fetch_add(1, Ordering::Relaxed);
        self.inner
            .diagnostics
            .active_uploads
            .fetch_sub(1, Ordering::Relaxed);
    }
}

/// Closes a write's handle, then removes its unique temporary file. Only a
/// temporary name is ever written, so removing it never touches a published
/// key or another writer's object.
async fn cleanup_write_target<'a, C, R, F>(temp_key: &'a str, close: C, remove: R)
where
    C: std::future::Future<Output = ()>,
    R: FnOnce(&'a str) -> F,
    F: std::future::Future<Output = Result<(), StorageError>>,
{
    close.await;
    // Removal of abandoned temporary data is best effort.
    let _ = remove(temp_key).await;
}

/// Closes a dropped write's handle and removes its temporary file. When the
/// upload was cancelled while pipelined SMB2 WRITE requests were in flight,
/// schedules connection recovery concurrently with the close so leaked SMB2
/// credits cannot starve the shared connection while the old handle closes.
async fn cleanup_dropped_write<'a, C, Rec, RecFut, R, RFut>(
    temp_key: &'a str,
    recover_in_flight: bool,
    close: C,
    recover: Rec,
    remove: R,
) where
    C: std::future::Future<Output = Result<(), StorageError>>,
    Rec: Fn() -> RecFut,
    RecFut: std::future::Future<Output = ()>,
    R: FnOnce(&'a str) -> RFut,
    RFut: std::future::Future<Output = Result<(), StorageError>>,
{
    if recover_in_flight {
        let recover_now = recover();
        let close_and_remove = cleanup_write_target(
            temp_key,
            async {
                let _ = close.await;
            },
            remove,
        );
        futures_util::future::join(recover_now, close_and_remove).await;
    } else {
        cleanup_write_target(
            temp_key,
            async {
                if let Err(error) = close.await
                    && error.is_retryable()
                {
                    recover().await;
                }
            },
            remove,
        )
        .await;
    }
}

struct WriteCleanupGuard {
    backend: SmbStorageBackend,
    target: String,
    file: Option<File>,
    generation: u64,
    cancelled_in_flight: Arc<AtomicBool>,
    armed: bool,
}

struct TempObjectCleanupGuard {
    backend: SmbStorageBackend,
    key: String,
    armed: bool,
}

impl TempObjectCleanupGuard {
    fn new(backend: SmbStorageBackend, key: String) -> Self {
        Self {
            backend,
            key,
            armed: true,
        }
    }

    async fn cleanup(&mut self) {
        if self.armed {
            // Removal of abandoned temporary data is best effort.
            let _ = self.backend.remove_file(&self.key).await;
            self.armed = false;
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempObjectCleanupGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let backend = self.backend.clone();
        let key = self.key.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                // Removal of abandoned temporary data is best effort.
                let _ = backend.remove_file(&key).await;
            });
        }
    }
}

impl WriteCleanupGuard {
    fn new(backend: SmbStorageBackend, target: String, file: File, generation: u64) -> Self {
        Self {
            backend,
            target,
            file: Some(file),
            generation,
            cancelled_in_flight: Arc::new(AtomicBool::new(false)),
            armed: true,
        }
    }

    fn file(&self) -> &File {
        self.file
            .as_ref()
            .expect("write cleanup guard must own a file while armed")
    }

    fn cancelled_in_flight(&self) -> &AtomicBool {
        &self.cancelled_in_flight
    }

    async fn cleanup(&mut self) {
        if !self.armed {
            return;
        }
        cleanup_write_target(
            &self.target,
            async {
                if let Some(file) = &self.file {
                    let close = self.backend.with_timeout("close", file.close()).await;
                    if let Err(error) = close
                        && error.is_retryable()
                    {
                        self.backend.recover_connection(self.generation).await;
                    }
                }
            },
            |key| self.backend.remove_file(key),
        )
        .await;
        self.armed = false;
        self.file.take();
    }

    fn disarm(&mut self) {
        self.armed = false;
        self.file.take();
    }
}

impl Drop for WriteCleanupGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Some(file) = self.file.take() else {
            return;
        };
        let backend = self.backend.clone();
        let target = self.target.clone();
        let generation = self.generation;
        let recover_in_flight = self.cancelled_in_flight.load(Ordering::Acquire);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let close_timeout = if recover_in_flight {
                    backend
                        .inner
                        .config
                        .operation_timeout
                        .min(CANCELLED_PIPELINE_CLOSE_TIMEOUT)
                } else {
                    backend.inner.config.operation_timeout
                };
                cleanup_dropped_write(
                    &target,
                    recover_in_flight,
                    async {
                        tokio::time::timeout(close_timeout, file.close())
                            .await
                            .map_err(|_| {
                                remote_error(
                                    StorageProviderErrorKind::Timeout,
                                    "close",
                                    "operation timed out",
                                    true,
                                )
                            })?
                            .map_err(|error| map_smb_error("close", error))
                    },
                    || backend.recover_connection(generation),
                    |key| backend.remove_file(key),
                )
                .await;
            });
        }
    }
}

fn read_request_limit(max_read_size: u32) -> Result<u32, StorageError> {
    if max_read_size == 0 {
        return Err(remote_error(
            StorageProviderErrorKind::Protocol,
            "read",
            "negotiated maximum read size is zero",
            false,
        ));
    }
    Ok(max_read_size.min(READ_REQUEST_CAP))
}

/// Create arguments for opening an existing blob without following reparse points.
fn open_existing_file_args(access: FileAccessMask) -> FileCreateArgs {
    let mut args = FileCreateArgs::make_open_existing(access.with_file_read_attributes(true));
    args.options = CreateOptions::new()
        .with_open_reparse_point(true)
        .with_non_directory_file(true);
    args
}

/// Create arguments for opening or creating a parent directory without following
/// reparse points.
fn ensure_directory_create_args() -> FileCreateArgs {
    FileCreateArgs {
        disposition: smb::CreateDisposition::OpenIf,
        attributes: FileAttributes::new().with_directory(true),
        options: CreateOptions::new()
            .with_directory_file(true)
            .with_open_reparse_point(true),
        desired_access: DirAccessMask::new()
            .with_list_directory(true)
            .with_read_attributes(true)
            .with_synchronize(true)
            .into(),
        share_access: None,
    }
}

/// Create arguments for opening a directory for enumeration without following
/// reparse points.
fn list_directory_open_args() -> FileCreateArgs {
    let mut args = FileCreateArgs::make_open_existing(
        DirAccessMask::new()
            .with_list_directory(true)
            .with_read_attributes(true)
            .with_synchronize(true)
            .into(),
    );
    args.options = CreateOptions::new()
        .with_directory_file(true)
        .with_open_reparse_point(true);
    args
}

/// Rejects an opened SMB handle whose server-reported attributes mark it as a
/// reparse point (symbolic link, junction, or mount point).
fn reject_reparse_point(operation: &'static str, reparse_point: bool) -> Result<(), StorageError> {
    if reparse_point {
        return Err(remote_error(
            StorageProviderErrorKind::Protocol,
            operation,
            "remote path is a reparse point",
            false,
        ));
    }
    Ok(())
}

/// Whether a directory enumeration entry is a reparse point and must be skipped
/// uniformly in both normal listing and temporary-file sweep modes.
fn skip_reparse_listed_entry(reparse_point: bool, sweep: Option<&SweepTally<'_>>) -> bool {
    if !reparse_point {
        return false;
    }
    if let Some(skips) = sweep {
        skips.reparse_points.fetch_add(1, Ordering::Relaxed);
    }
    true
}

/// Create arguments for a unique temporary file. Overwriting makes a replayed
/// CREATE, after a lost response, open the same new file. Setting
/// `FILE_OPEN_REPARSE_POINT` prevents following a pre-planted reparse point.
fn temp_create_args() -> FileCreateArgs {
    FileCreateArgs::make_overwrite(
        FileAttributes::new(),
        CreateOptions::new()
            .with_open_reparse_point(true)
            .with_non_directory_file(true),
    )
}

fn transfer_limiter_closed() -> StorageError {
    remote_error(
        StorageProviderErrorKind::Protocol,
        "transfer",
        "transfer limiter is closed",
        false,
    )
}

#[async_trait]
impl BlobStore for SmbStorageBackend {
    async fn delete_blob_once(&self, key: &str) -> Result<(), StorageError> {
        validate_blob_key(key)?;
        self.remove_file_once(key).await
    }

    fn backend(&self) -> StorageBackend {
        StorageBackend::Smb
    }

    async fn put_blob(
        &self,
        key: &str,
        body: StorageByteStream,
        _options: BlobPutOptions,
    ) -> Result<BlobWriteOutcome, StorageError> {
        // Checks the caller's key, not the longer temporary key.
        self.check_write_policy(key)?;
        let temp = temp_key(key)?;
        let (outcome, mut upload) = self.write_file(&temp, body).await?;
        if let Err(error) = self.rename_written_file(&upload, key).await {
            upload.cleanup().await;
            return Err(error);
        }
        upload.disarm();
        Ok(outcome)
    }

    async fn put_blob_if_not_exists(
        &self,
        key: &str,
        body: StorageByteStream,
        _options: BlobPutOptions,
    ) -> Result<Option<BlobWriteOutcome>, StorageError> {
        // The body is written to a unique temporary file, so the key never
        // holds a partial object, then published as a hard link at the key
        // that the server refuses atomically when the key exists. Checks the
        // caller's key, not the longer temporary key.
        self.check_write_policy(key)?;
        let temp = temp_key(key)?;
        let (outcome, mut upload) = self.write_file(&temp, body).await?;
        // Cancellation removes the temporary name only; a link the server
        // already made at the key keeps the object there.
        let result = self.link_without_replace(&upload, key).await;
        let decision = match result {
            Ok(result) => {
                // The handle has already been closed or attempted.
                upload.disarm();
                let mut cleanup = TempObjectCleanupGuard::new(self.clone(), temp);
                let decision = decide_publish(Ok(result));
                if decision.removes_temp() {
                    cleanup.cleanup().await;
                } else {
                    cleanup.disarm();
                }
                decision
            }
            Err(error) => {
                upload.cleanup().await;
                PublishDecision::Failed(error)
            }
        };
        match decision {
            PublishDecision::Created => Ok(Some(outcome)),
            PublishDecision::Taken => Ok(None),
            PublishDecision::Failed(error) => Err(error),
            PublishDecision::Unknown(error) => Err(StorageError::single_attempt(error)),
        }
    }

    async fn get_blob(&self, key: &str) -> Result<BlobBody, StorageError> {
        self.read_blob(key, None).await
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
        self.read_blob(key, Some(range)).await
    }

    async fn blob_exists(&self, key: &str) -> Result<bool, StorageError> {
        validate_blob_key(key)?;
        match self
            .open_file(key, FileAccessMask::new().with_generic_read(true))
            .await
        {
            Ok(file) => {
                let generation = self.client_snapshot().await.generation;
                match self.with_timeout("close", file.close()).await {
                    Ok(()) => Ok(true),
                    Err(error) if error.is_retryable() => {
                        self.reconnect_after(generation).await?;
                        Ok(true)
                    }
                    Err(error) => Err(error),
                }
            }
            Err(error) if is_not_found(&error) => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn head_blob(&self, key: &str) -> Result<Option<BlobMetadata>, StorageError> {
        validate_blob_key(key)?;
        let (file, generation, _, last_modified) = match self
            .open_file_with_facts(key, FileAccessMask::new().with_generic_read(true))
            .await
        {
            Ok(opened) => opened,
            Err(error) if is_not_found(&error) => return Ok(None),
            Err(error) => return Err(error),
        };
        let size = file
            .get_len()
            .await
            .map_err(|error| map_smb_error("open", error))?;
        match self.with_timeout("close", file.close()).await {
            Ok(()) => {}
            Err(error) if error.is_retryable() => {
                self.reconnect_after(generation).await?;
            }
            Err(error) => return Err(error),
        }
        Ok(Some(BlobMetadata {
            key: key.to_string(),
            size_bytes: Some(size),
            sha256_hex: None,
            etag: None,
            last_modified,
        }))
    }

    async fn list_blobs_page(
        &self,
        prefix: &str,
        continuation: Option<String>,
        limit: usize,
    ) -> Result<BlobListPage, StorageError> {
        check_listing_prefix(prefix)?;
        if limit == 0 {
            return Err(StorageError::PreconditionFailed {
                key: prefix.to_string(),
                condition: "list limit must be greater than zero".to_string(),
            });
        }
        let position = continuation
            .as_deref()
            .map(ListingContinuation::parse)
            .transpose()?
            .unwrap_or_default();
        let pages = position.next_page()?;
        let keys = self.collect_page(prefix, &position, limit).await?;
        finish_listing_page(
            &position,
            pages,
            keys,
            limit,
            self.inner.config.max_listing_entries,
        )
    }

    /// Lists the full tree in one pass, within one deadline and set of limits.
    async fn list_blobs(&self, prefix: &str) -> Result<Vec<String>, StorageError> {
        check_listing_prefix(prefix)?;
        let mut keys = self.collect_keys(prefix).await?;
        keys.retain(|key| key.starts_with(prefix));
        Ok(keys)
    }

    async fn delete_blob(&self, key: &str) -> Result<(), StorageError> {
        validate_blob_key(key)?;
        self.remove_file(key).await
    }

    async fn observe_capacity(&self) -> Result<crate::StorageCapacityObservation, StorageError> {
        self.observe_capacity_inner().await
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SmbCapacityBytes {
    caller_available_bytes: u64,
    total_bytes: u64,
    physical_free_bytes: u64,
}

fn smb_capacity_binding(
    config: &SmbStorageConfig,
    server_guid: Uuid,
    canonical_keys: bool,
) -> crate::StorageCapacityBinding {
    let server = config.server.trim().to_ascii_lowercase();
    let share = config.share.trim();
    let destination = match config.root_prefix.as_deref() {
        Some(prefix) => format!("smb://{server}:{}/{share}/{prefix}", config.port),
        None => format!("smb://{server}:{}/{share}", config.port),
    };
    let account_identity = format!("smb:{}", config.authenticated_username());
    let placement_identity = Some(format!("smb-server-guid:{server_guid}"));
    let min_dialect = match config.min_dialect {
        SmbDialect::Smb2_0_2 => "2.0.2",
        SmbDialect::Smb2_1 => "2.1",
        SmbDialect::Smb3_0 => "3.0",
        SmbDialect::Smb3_0_2 => "3.0.2",
        SmbDialect::Smb3_1_1 => "3.1.1",
    };
    let require_encryption = if config.require_encryption {
        "true"
    } else {
        "false"
    };
    let portable_keys = if config.portable_keys {
        "true"
    } else {
        "false"
    };
    let canonical_keys = if canonical_keys { "true" } else { "false" };
    crate::StorageCapacityBinding::new(
        StorageBackend::Smb,
        destination,
        account_identity,
        placement_identity,
        &[
            ("min_dialect", min_dialect),
            ("require_encryption", require_encryption),
            ("portable_keys", portable_keys),
            ("canonical_keys", canonical_keys),
        ],
    )
}

fn smb_full_size_to_capacity(
    info: &smb::FileFsFullSizeInformation,
) -> Result<SmbCapacityBytes, StorageError> {
    if info.bytes_per_sector == 0 || info.sectors_per_allocation_unit == 0 {
        return Err(remote_error(
            StorageProviderErrorKind::Protocol,
            "observe_capacity",
            "server reported zero sector or allocation unit size",
            false,
        ));
    }
    // MS-FSCC FileFsFullSizeInformation encodes allocation unit counts as signed
    // 64-bit LARGE_INTEGERs. Reject negative values (sign bit set) before
    // converting to byte counts.
    let total_units = validate_non_negative_smb_units(
        info.total_allocation_units,
        "server reported negative total allocation units",
    )?;
    let caller_available_units = validate_non_negative_smb_units(
        info.caller_available_allocation_units,
        "server reported negative caller-available allocation units",
    )?;
    let actual_available_units = validate_non_negative_smb_units(
        info.actual_available_allocation_units,
        "server reported negative actual-available allocation units",
    )?;
    let allocation_unit_bytes = u64::from(info.sectors_per_allocation_unit)
        .checked_mul(u64::from(info.bytes_per_sector))
        .ok_or_else(|| {
            remote_error(
                StorageProviderErrorKind::Protocol,
                "observe_capacity",
                "SMB allocation unit byte size overflowed",
                false,
            )
        })?;
    let caller_available_bytes = caller_available_units
        .checked_mul(allocation_unit_bytes)
        .ok_or_else(|| {
            remote_error(
                StorageProviderErrorKind::Protocol,
                "observe_capacity",
                "SMB caller-available capacity overflowed",
                false,
            )
        })?;
    let physical_free_bytes = actual_available_units
        .checked_mul(allocation_unit_bytes)
        .ok_or_else(|| {
            remote_error(
                StorageProviderErrorKind::Protocol,
                "observe_capacity",
                "SMB physical free capacity overflowed",
                false,
            )
        })?;
    let total_bytes = total_units
        .checked_mul(allocation_unit_bytes)
        .ok_or_else(|| {
            remote_error(
                StorageProviderErrorKind::Protocol,
                "observe_capacity",
                "SMB total capacity overflowed",
                false,
            )
        })?;
    crate::capacity::validate_reported_capacity_bytes(
        caller_available_bytes,
        total_bytes,
        physical_free_bytes,
    )
    .map_err(|reason| {
        remote_error(
            StorageProviderErrorKind::Protocol,
            "observe_capacity",
            reason,
            false,
        )
    })?;
    Ok(SmbCapacityBytes {
        caller_available_bytes,
        total_bytes,
        physical_free_bytes,
    })
}

fn validate_non_negative_smb_units(raw: u64, message: &'static str) -> Result<u64, StorageError> {
    if i64::try_from(raw).is_err() {
        return Err(remote_error(
            StorageProviderErrorKind::Protocol,
            "observe_capacity",
            message,
            false,
        ));
    }
    Ok(raw)
}

fn is_unsupported_fs_info_error(error: &smb::Error) -> bool {
    matches!(
        smb_status(error),
        Some(status)
            if status == Status::NotSupported as u32
                || status == Status::InvalidInfoClass as u32
                || status == Status::NotImplemented as u32
                || status == Status::DeviceFeatureNotSupported as u32
    )
}

impl SmbStorageBackend {
    async fn observe_capacity_inner(
        &self,
    ) -> Result<crate::StorageCapacityObservation, StorageError> {
        let target = match self.inner.config.root_prefix.as_deref() {
            Some(prefix) => self.share_path()?.with_path(prefix),
            None => self.share_path()?.with_path(""),
        };
        let open_args = list_directory_open_args();
        let binding = smb_capacity_binding(
            &self.inner.config,
            self.inner.server_guid,
            self.canonical_keys,
        );

        for attempt in 0..2 {
            let snapshot = self.client_snapshot().await;
            let resource = match self
                .with_timeout(
                    "observe_capacity",
                    snapshot.client.create_file(&target, &open_args),
                )
                .await
            {
                Ok(resource) => resource,
                Err(error) if error.is_retryable() => {
                    self.reconnect_after(snapshot.generation).await?;
                    if attempt == 1 {
                        return Err(error);
                    }
                    continue;
                }
                Err(error) => return Err(error),
            };
            let directory = match resource {
                Resource::Directory(directory) => directory,
                other => {
                    let _ = self.with_timeout("close", close_resource(other)).await;
                    return Err(remote_error(
                        StorageProviderErrorKind::Protocol,
                        "observe_capacity",
                        "configured SMB destination is not a directory",
                        false,
                    ));
                }
            };
            let basic: Result<FileBasicInformation, _> = self
                .with_timeout("observe_capacity", directory.query_info())
                .await;
            let basic = match basic {
                Ok(basic) => basic,
                Err(error) => {
                    let _ = self.with_timeout("close", directory.close()).await;
                    if error.is_retryable() {
                        self.reconnect_after(snapshot.generation).await?;
                        if attempt == 1 {
                            return Err(error);
                        }
                        continue;
                    }
                    return Err(error);
                }
            };
            if let Err(error) =
                reject_reparse_point("observe_capacity", basic.file_attributes.reparse_point())
            {
                let _ = self.with_timeout("close", directory.close()).await;
                return Err(error);
            }
            if !basic.file_attributes.directory() {
                let _ = self.with_timeout("close", directory.close()).await;
                return Err(remote_error(
                    StorageProviderErrorKind::Protocol,
                    "observe_capacity",
                    "configured SMB destination is not a directory",
                    false,
                ));
            }
            let fs_info_result = tokio::time::timeout(
                self.inner.config.operation_timeout,
                directory.query_fs_info::<smb::FileFsFullSizeInformation>(),
            )
            .await;
            let close_result = self.with_timeout("close", directory.close()).await;
            if let Err(close_err) = &close_result
                && close_err.is_retryable()
            {
                self.recover_connection(snapshot.generation).await;
            }
            match fs_info_result {
                Ok(Ok(fs_info)) => {
                    let bytes = smb_full_size_to_capacity(&fs_info)?;
                    let observed_at = OffsetDateTime::now_utc();
                    let expires_at = Some(crate::capacity::default_expires_at(observed_at));
                    return Ok(crate::StorageCapacityObservation::caller_available(
                        bytes.caller_available_bytes,
                        Some(bytes.total_bytes),
                        Some(bytes.physical_free_bytes),
                        binding,
                        observed_at,
                        expires_at,
                    ));
                }
                Ok(Err(error)) if is_unsupported_fs_info_error(&error) => {
                    let observed_at = OffsetDateTime::now_utc();
                    let expires_at = Some(crate::capacity::default_expires_at(observed_at));
                    return Ok(crate::StorageCapacityObservation::unsupported(
                        binding,
                        observed_at,
                    )
                    .with_expires_at(expires_at));
                }
                Ok(Err(error)) => {
                    let mapped = map_smb_error("observe_capacity", error);
                    if mapped.is_retryable() {
                        self.reconnect_after(snapshot.generation).await?;
                        if attempt == 1 {
                            return Err(mapped);
                        }
                        continue;
                    }
                    return Err(mapped);
                }
                Err(_) => {
                    let timeout_err = remote_error(
                        StorageProviderErrorKind::Timeout,
                        "observe_capacity",
                        "operation timed out",
                        true,
                    );
                    self.reconnect_after(snapshot.generation).await?;
                    if attempt == 1 {
                        return Err(timeout_err);
                    }
                }
            }
        }
        unreachable!("SMB capacity observation loop always returns")
    }
}

/// Why a link request did not create the link.
#[derive(Debug)]
enum LinkFailure {
    /// The server refused it with a verified status, so no link was made.
    Refused(StorageError),
    /// The response was lost, timed out or could not be verified, so the
    /// server may have made the link.
    Unknown(StorageError),
}

/// Classifies a failed link request. Only a status in a response the client
/// verified, other than a transient one, shows that the server did not link.
///
/// A status-bearing error is not proof of verification on its own. On a ready
/// session the vendored client accepts exactly one status without a
/// signature or encryption: `STATUS_PENDING`, an interim answer that anyone
/// on the path could forge. It may surface as either status variant, so it
/// is an unknown outcome whatever its variant. The client's other unsigned
/// exemptions cannot reach a link: SessionSetup responses before the session
/// is ready, and guest or anonymous sessions, which this backend refuses.
fn classify_link_error(error: smb::Error) -> LinkFailure {
    let status = match &error {
        smb::Error::UnexpectedMessageStatus(status)
        | smb::Error::ReceivedErrorMessage(status, _) => Some(*status),
        _ => None,
    };
    let verified_refusal = status.is_some_and(|status| status != Status::Pending as u32);
    let mapped = map_smb_error("link", error);
    if verified_refusal && !mapped.is_retryable() {
        LinkFailure::Refused(mapped)
    } else {
        LinkFailure::Unknown(mapped)
    }
}

/// A publishing link's outcome and the result of closing the handle that
/// sent it. An outer error means no link was requested.
type PublishAttempt = Result<(Result<(), LinkFailure>, Result<(), StorageError>), StorageError>;

/// The outcome of a conditional write's publishing link.
#[derive(Debug)]
enum PublishDecision {
    /// The key now holds this writer's object.
    Created,
    /// Another writer's object holds the key.
    Taken,
    /// Nothing was published.
    Failed(StorageError),
    /// The link may or may not have been made.
    Unknown(StorageError),
}

impl PublishDecision {
    /// Whether the temporary name may be removed. After an unknown outcome
    /// it is left alone, as an orphan that listings hide: nothing about it
    /// is certain, so nothing touches it.
    fn removes_temp(&self) -> bool {
        !matches!(self, Self::Unknown(_))
    }
}

/// Decides a conditional write from its publishing link. The close of the
/// handle that sent the link does not change the outcome: a link the server
/// made, or refused, stays so whatever the close reports.
fn decide_publish(published: PublishAttempt) -> PublishDecision {
    let linked = match published {
        Ok((linked, _closed)) => linked,
        // Publication stopped before requesting the link.
        Err(error) => return PublishDecision::Failed(error),
    };
    match linked {
        Ok(()) => PublishDecision::Created,
        Err(LinkFailure::Refused(error)) if is_collision(&error) => PublishDecision::Taken,
        Err(LinkFailure::Refused(error)) => PublishDecision::Failed(error),
        Err(LinkFailure::Unknown(error)) => PublishDecision::Unknown(error),
    }
}

/// `FileLinkInformation` naming `destination`, a share-relative path with
/// `\` separators, that never replaces an existing file. The type keeps its
/// root-directory field private, so it is decoded from its MS-FSCC 2.4.8.2
/// wire form: `ReplaceIfExists` (1 byte), 7 reserved bytes, `RootDirectory`
/// (8 bytes, zero for network operations), `FileNameLength` (4 bytes) and the
/// UTF-16LE name.
fn link_information(destination: &str) -> Result<FileLinkInformation, StorageError> {
    use binrw::BinRead;

    let name: Vec<u8> = destination
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let name_length = u32::try_from(name.len()).map_err(|_| {
        remote_error(
            StorageProviderErrorKind::Protocol,
            "link",
            "link target name is too long",
            false,
        )
    })?;
    let mut wire = Vec::with_capacity(20 + name.len());
    wire.push(0);
    wire.extend_from_slice(&[0; 7]);
    wire.extend_from_slice(&0_u64.to_le_bytes());
    wire.extend_from_slice(&name_length.to_le_bytes());
    wire.extend_from_slice(&name);
    FileLinkInformation::read_le(&mut std::io::Cursor::new(wire)).map_err(|error| {
        remote_error(
            StorageProviderErrorKind::Protocol,
            "link",
            format!("link information could not be encoded: {error}"),
            false,
        )
    })
}

async fn remove_file_without_replay<H, O, D, F>(open: O, dispose: D) -> Result<(), StorageError>
where
    O: std::future::Future<Output = Result<H, StorageError>>,
    D: FnOnce(H) -> F,
    F: std::future::Future<Output = Result<(), StorageError>>,
{
    // A future and FnOnce encode a single open/dispose attempt. An ambiguous
    // mutation error is returned directly, never followed by a new path open.
    let handle = match open.await {
        Ok(handle) => handle,
        Err(error) if is_not_found(&error) => return Ok(()),
        Err(error) => return Err(StorageError::single_attempt(error)),
    };
    dispose(handle).await.map_err(StorageError::single_attempt)
}

/// Connects, authenticates and opens the share.
///
/// When `expected_server_guid` is set, every connection the client makes
/// refuses a server reporting another GUID during negotiation, before session
/// setup sends the NTLM response.
async fn connect_client(
    config: &SmbStorageConfig,
    generation: u64,
    expected_server_guid: Option<Uuid>,
) -> Result<ConnectedClient, StorageError> {
    let client = Client::new(client_config(config, expected_server_guid));
    let share = UncPath::new(&config.server)
        .and_then(|path| path.with_share(&config.share))
        .map_err(|error| map_smb_error("connect", error))?;
    let username = config.authenticated_username();
    tokio::time::timeout(
        config.connect_timeout,
        client.share_connect(
            &share,
            &username,
            config.password.expose_secret().to_owned(),
        ),
    )
    .await
    .map_err(|_| {
        remote_error(
            StorageProviderErrorKind::Timeout,
            "connect",
            "SMB negotiation, authentication, or share connection timed out",
            true,
        )
    })?
    .map_err(|error| map_smb_error("connect", error))?;
    let connection = client
        .get_connection(&config.server)
        .await
        .map_err(|error| map_smb_error("connect", error))?;
    let info = connection.conn_info().ok_or_else(|| {
        remote_error(
            StorageProviderErrorKind::Protocol,
            "connect",
            "negotiated connection information is unavailable",
            false,
        )
    })?;
    let server_guid = uuid_from_guid(info.negotiation.server_guid);
    if expected_server_guid.is_some_and(|expected| expected != server_guid) {
        // Unreachable while negotiation enforces the pin; fail closed anyway.
        return Err(map_smb_error("connect", smb::Error::ServerGuidMismatch));
    }
    let negotiated_dialect = SmbDialect::from_protocol(info.negotiation.dialect_rev);
    // The client offers no lower dialect and refuses a server that selects
    // one; fail closed here too.
    check_negotiated_dialect(config.min_dialect, negotiated_dialect)?;
    let max_read_size = info.negotiation.max_read_size;
    let max_write_size = info.negotiation.max_write_size;
    let max_transact_size = info.negotiation.max_transact_size;
    let write_request_payload_limit = write_request_payload_limit(max_write_size)?;

    // smb-rs does not expose the authenticated SessionInfo through its public
    // high-level client. This backend refuses guest/anonymous fallback, so an
    // authenticated non-encrypted session is signed; required encryption is
    // forced by ConnectionConfig and therefore active after share_connect.
    let signing_active = true;
    let encryption_active = config.require_encryption;
    drop(connection);

    Ok(ConnectedClient {
        client: Arc::new(client),
        generation,
        properties: SmbConnectionProperties {
            server_guid,
            negotiated_dialect,
            signing_active,
            encryption_active,
            max_read_size,
            max_write_size,
            max_transact_size,
            write_request_payload_limit,
        },
    })
}

/// Collects at most `limit` bytes, failing as soon as the stream yields more.
/// Unlike [`crate::collect_storage_stream`], it never trusts a size hint.
async fn collect_bounded(stream: StorageByteStream, limit: usize) -> Result<Bytes, StorageError> {
    let mut bytes = bytes::BytesMut::with_capacity(limit);
    let mut inner = stream.into_inner();
    while let Some(chunk) = inner.next().await {
        let chunk = chunk?;
        if chunk.len() > limit - bytes.len() {
            return Err(probe_mismatch());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes.freeze())
}

fn probe_mismatch() -> StorageError {
    remote_error(
        StorageProviderErrorKind::Protocol,
        "probe",
        "probe file contents did not match",
        false,
    )
}

async fn close_resource(resource: Resource) -> smb::Result<()> {
    match resource {
        Resource::File(file) => file.close().await,
        Resource::Directory(directory) => directory.close().await,
        Resource::Pipe(pipe) => pipe.close().await,
    }
}

/// Derives the unique temporary key `put_blob` writes before renaming.
///
/// The temporary name is `.<uuid>.uploading` beside the target, independent of
/// the target's name: a random v4 UUID keeps it collision-safe, and every
/// valid name component therefore fits the server's 255-unit limit. The
/// caller's key is checked against [`MAX_KEY_BYTES`] first, so a key the
/// backend accepts is never refused because of its temporary name.
fn temp_key(key: &str) -> Result<String, StorageError> {
    check_key(key)?;
    let (parent, _) = key.rsplit_once('/').unwrap_or(("", key));
    let temp_name = temp_file_name();
    let temp = if parent.is_empty() {
        temp_name
    } else {
        format!("{parent}/{temp_name}")
    };
    validate_blob_key(&temp)?;
    Ok(temp)
}

/// The NT status of a server's error response, if it is one.
fn smb_status(error: &smb::Error) -> Option<u32> {
    match error {
        smb::Error::UnexpectedMessageStatus(status)
        | smb::Error::ReceivedErrorMessage(status, _) => Some(*status),
        _ => None,
    }
}

/// `STATUS_FILE_IS_A_DIRECTORY`: a non-directory open named a directory.
const STATUS_FILE_IS_A_DIRECTORY: u32 = 0xC000_00BA;

/// `STATUS_DELETE_PENDING`: the file has a pending delete and closes for good
/// once its last handle closes.
const STATUS_DELETE_PENDING: u32 = 0xC000_0056;

fn map_io_error(operation: &'static str, error: std::io::Error) -> StorageError {
    let kind = match error.kind() {
        std::io::ErrorKind::TimedOut => StorageProviderErrorKind::Timeout,
        std::io::ErrorKind::ConnectionAborted
        | std::io::ErrorKind::ConnectionReset
        | std::io::ErrorKind::BrokenPipe
        | std::io::ErrorKind::NotConnected
        | std::io::ErrorKind::UnexpectedEof => StorageProviderErrorKind::ConnectionLost,
        std::io::ErrorKind::PermissionDenied => StorageProviderErrorKind::PermissionDenied,
        std::io::ErrorKind::NotFound => StorageProviderErrorKind::RemotePathNotFound,
        std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded => {
            StorageProviderErrorKind::Capacity
        }
        _ => StorageProviderErrorKind::Protocol,
    };
    let retryable = matches!(
        kind,
        StorageProviderErrorKind::Timeout
            | StorageProviderErrorKind::ConnectionLost
            | StorageProviderErrorKind::Connectivity
    );
    remote_error(kind, operation, error.to_string(), retryable)
}

fn map_smb_error(operation: &'static str, error: smb::Error) -> StorageError {
    let status = match &error {
        smb::Error::UnexpectedMessageStatus(status)
        | smb::Error::ReceivedErrorMessage(status, _) => Some(*status),
        _ => None,
    };
    let kind = match status {
        Some(value) if value == Status::LogonFailure as u32 => {
            StorageProviderErrorKind::Authentication
        }
        Some(value) if value == Status::AccessDenied as u32 => {
            StorageProviderErrorKind::PermissionDenied
        }
        Some(value) if value == Status::BadNetworkName as u32 => {
            StorageProviderErrorKind::ContainerNotFound
        }
        Some(value)
            if value == Status::ObjectNameNotFound as u32
                || value == Status::ObjectPathNotFound as u32 =>
        {
            StorageProviderErrorKind::RemotePathNotFound
        }
        // Opening an existing key whose file another handle is deleting: the
        // key is already gone for readers, and for deletion, which succeeds
        // as it would once the delete completes. A create keeps this status.
        Some(STATUS_DELETE_PENDING) if operation == "open" => {
            StorageProviderErrorKind::RemotePathNotFound
        }
        Some(value) if value == Status::ObjectNameCollision as u32 => {
            StorageProviderErrorKind::ConditionalCreateConflict
        }
        Some(value) if value == Status::IoTimeout as u32 => StorageProviderErrorKind::Timeout,
        Some(value)
            if value == Status::NetworkNameDeleted as u32
                || value == Status::UserSessionDeleted as u32
                || value == Status::NetworkSessionExpired as u32 =>
        {
            StorageProviderErrorKind::ConnectionLost
        }
        _ => match &error {
            smb::Error::TransportError(smb::transport::TransportError::Timeout(_))
            | smb::Error::OperationTimeout(_, _) => StorageProviderErrorKind::Timeout,
            smb::Error::TransportError(smb::transport::TransportError::NotConnected)
            | smb::Error::ConnectionStopped => StorageProviderErrorKind::ConnectionLost,
            smb::Error::MessageProcessingError(message)
                if message.contains("Failed to send message to worker") =>
            {
                StorageProviderErrorKind::ConnectionLost
            }
            smb::Error::TransportError(smb::transport::TransportError::IoError(_))
            | smb::Error::IoError(_) => StorageProviderErrorKind::Connectivity,
            smb::Error::SspiError(_) => StorageProviderErrorKind::Authentication,
            smb::Error::NegotiationError(_)
            | smb::Error::SignatureVerificationFailed
            | smb::Error::CryptoError(_) => StorageProviderErrorKind::SecurityNegotiation,
            // The client rejected an unsigned or unencrypted response before
            // evaluating its status. Its operation's outcome is unknown.
            smb::Error::UnverifiedMessage(_) => StorageProviderErrorKind::SecurityNegotiation,
            // The server's identity changed; it was refused before any
            // credential was sent. Retrying cannot succeed.
            smb::Error::ServerGuidMismatch => StorageProviderErrorKind::SecurityNegotiation,
            _ => StorageProviderErrorKind::Protocol,
        },
    };
    let retryable = matches!(
        kind,
        StorageProviderErrorKind::Connectivity
            | StorageProviderErrorKind::Timeout
            | StorageProviderErrorKind::ConnectionLost
    );
    remote_error(kind, operation, error.to_string(), retryable)
}

fn remote_error(
    kind: StorageProviderErrorKind,
    operation: impl Into<String>,
    message: impl Into<String>,
    retryable: bool,
) -> StorageError {
    StorageError::RemoteProvider {
        backend: StorageBackend::Smb.as_str().to_string(),
        kind,
        operation: operation.into(),
        message: message.into(),
        retryable,
    }
}

/// Whether the server reported that a path does not exist.
///
/// `blob_exists`, `head_blob` and deletion treat this as authoritative. That is
/// sound only because the connection refuses guest or anonymous sessions, and
/// the vendored client verifies a response's signature or encryption before it
/// evaluates its status (GHSA-439h-2cx8-xwgx), so an on-path party cannot
/// forge a not-found status.
fn is_not_found(error: &StorageError) -> bool {
    matches!(
        error,
        StorageError::RemoteProvider {
            kind: StorageProviderErrorKind::RemotePathNotFound,
            ..
        }
    )
}

fn is_collision(error: &StorageError) -> bool {
    matches!(
        error,
        StorageError::RemoteProvider {
            kind: StorageProviderErrorKind::ConditionalCreateConflict,
            ..
        }
    )
}

fn provider_error_kind(error: &StorageError) -> Option<StorageProviderErrorKind> {
    match error {
        StorageError::RemoteProvider { kind, .. } => Some(*kind),
        _ => None,
    }
}

#[cfg(test)]
mod tests;

mod config;
mod listing;
mod sweep;
mod write;

pub use config::{
    SmbBackendDiagnostics, SmbDialect, SmbProbeOptions, SmbProbeResult, SmbStorageConfig,
};
#[cfg(feature = "smb-sweep-test-hooks")]
pub use sweep::{
    SmbHeldDirectory, SmbSweepBarrier, SmbSweepCandidate, SmbSweepClose, SmbSweepCloseBarrier,
    SmbSweepCloseOutcome, SmbSweepSessionSeverer,
};
pub use sweep::{SmbRepositoryQuiesced, SmbTempSweepError, SmbTempSweepReport};

use config::*;
use listing::*;
use sweep::*;
#[cfg(test)]
use write::SmbBlockWriter;
use write::{TimedSmbBlockWriter, write_request_payload_limit, write_stream_to_writer};
