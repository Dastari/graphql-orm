//! Native SMB2/SMB3 blob storage.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt,
    sync::{
        Arc, Weak,
        atomic::{AtomicU64, Ordering},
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

/// Lowest SMB2/SMB3 dialect accepted by a native SMB backend.
///
/// The default is SMB 3.1.1, the only dialect whose negotiation is protected
/// by pre-authentication integrity. A lower minimum is an explicit opt-in for
/// servers that cannot negotiate SMB 3.1.1: the client does not validate an
/// earlier negotiation, so an on-path party could select any offered dialect.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum SmbDialect {
    /// SMB 2.0.2.
    Smb2_0_2,
    /// SMB 2.1.
    Smb2_1,
    /// SMB 3.0.
    Smb3_0,
    /// SMB 3.0.2.
    Smb3_0_2,
    /// SMB 3.1.1, the default.
    #[default]
    Smb3_1_1,
}

impl SmbDialect {
    fn protocol(self) -> Dialect {
        match self {
            Self::Smb2_0_2 => Dialect::Smb0202,
            Self::Smb2_1 => Dialect::Smb021,
            Self::Smb3_0 => Dialect::Smb030,
            Self::Smb3_0_2 => Dialect::Smb0302,
            Self::Smb3_1_1 => Dialect::Smb0311,
        }
    }

    fn from_protocol(value: Dialect) -> Self {
        match value {
            Dialect::Smb0202 => Self::Smb2_0_2,
            Dialect::Smb021 => Self::Smb2_1,
            Dialect::Smb030 => Self::Smb3_0,
            Dialect::Smb0302 => Self::Smb3_0_2,
            Dialect::Smb0311 => Self::Smb3_1_1,
        }
    }
}

/// Runtime configuration for a native SMB2/SMB3 storage connection.
#[derive(Clone)]
pub struct SmbStorageConfig {
    /// DNS name or IP address. UNC URLs and local paths are rejected.
    pub server: String,
    /// TCP port, normally 445.
    pub port: u16,
    /// SMB share name without separators.
    pub share: String,
    /// Optional provider root expressed as a safe blob-key prefix.
    pub root_prefix: Option<String>,
    /// Username used for NTLM authentication. Use a dedicated, least-privilege
    /// service account for this backend.
    pub username: String,
    /// Password used for NTLM authentication. Debug output is redacted. NTLM
    /// exposes a challenge response that can be attacked offline, so use a
    /// long, random password that is not used anywhere else.
    pub password: SecretString,
    /// Optional NTLM domain or workgroup.
    pub domain: Option<String>,
    /// Lowest accepted dialect; SMB 3.1.1 by default. The client offers only
    /// dialects from this one up, and a connection whose server selects a
    /// lower dialect fails. SMB1 is never offered. See [`SmbDialect`] before
    /// lowering it.
    pub min_dialect: SmbDialect,
    /// Require signed authenticated SMB messages. Must be `true`, the
    /// default: the client signs every authenticated session and refuses
    /// guest sessions, so it cannot turn signing off, and
    /// [`SmbStorageConfig::validate`] refuses `false`.
    pub require_signing: bool,
    /// Require SMB3 encryption for the session.
    pub require_encryption: bool,
    /// DNS/TCP connection deadline.
    pub connect_timeout: Duration,
    /// Deadline for each storage operation.
    pub operation_timeout: Duration,
    /// Maximum number of SMB READ and WRITE requests in flight at once. A
    /// request holds its permit only until its response arrives, so an open
    /// download or an upload waiting for its body holds none.
    pub max_transfer_concurrency: usize,
    /// Server GUID the server must report during negotiation. When `None`, the
    /// GUID reported by the first successful connection is pinned instead.
    /// Either way, a reconnect to a server reporting another GUID is refused
    /// before authentication. See [`SmbProbeResult::server_guid`].
    pub expected_server_guid: Option<Uuid>,
    /// Deepest directory nesting a listing descends below the root prefix;
    /// 64 by default. A deeper listing fails instead of returning a partial
    /// result.
    pub max_listing_depth: usize,
    /// Most directory entries, files and directories, one listing may
    /// enumerate; 1,000,000 by default. A larger listing fails instead of
    /// returning a partial result.
    pub max_listing_entries: usize,
    /// Overall deadline for one complete listing, including its retry after
    /// a reconnect, in addition to `operation_timeout` for each request;
    /// 15 minutes by default.
    pub listing_timeout: Duration,
    /// Most bytes of names and paths one listing may accumulate; 256 MiB by
    /// default. A larger listing fails instead of returning a partial result.
    pub max_listing_bytes: usize,
    /// Write only keys that [`validate_portable_blob_key`] accepts; `false`
    /// by default. Enable it for a share on a Windows server, or on any
    /// server whose clients include Windows, where a trailing dot or space,
    /// a reserved device name or a character such as `?` would be stripped,
    /// open a device or be refused. It applies to new writes only: the
    /// written path, root prefix included, must be portable, and a refused
    /// write fails with `InvalidStorageKey` before any request. Reads,
    /// deletes and listings of existing keys keep the ordinary validation,
    /// so objects written before the mode was enabled stay listed, readable
    /// and deletable. It does not resolve case-folding or Unicode
    /// normalisation aliasing.
    ///
    /// [`validate_portable_blob_key`]: crate::validate_portable_blob_key
    pub portable_keys: bool,
}

impl SmbStorageConfig {
    /// Creates a configuration with secure defaults for port, dialect, and signing.
    #[must_use]
    pub fn new(
        server: impl Into<String>,
        share: impl Into<String>,
        username: impl Into<String>,
        password: SecretString,
    ) -> Self {
        Self {
            server: server.into(),
            port: DEFAULT_PORT,
            share: share.into(),
            root_prefix: None,
            username: username.into(),
            password,
            domain: None,
            min_dialect: SmbDialect::default(),
            require_signing: true,
            require_encryption: false,
            connect_timeout: Duration::from_secs(10),
            operation_timeout: Duration::from_secs(60),
            max_transfer_concurrency: DEFAULT_TRANSFER_CONCURRENCY,
            expected_server_guid: None,
            max_listing_depth: DEFAULT_MAX_LISTING_DEPTH,
            max_listing_entries: DEFAULT_MAX_LISTING_ENTRIES,
            listing_timeout: DEFAULT_LISTING_TIMEOUT,
            max_listing_bytes: DEFAULT_MAX_LISTING_BYTES,
            portable_keys: false,
        }
    }

    /// Validates all non-secret fields and ensures explicit credentials exist.
    ///
    /// # Errors
    ///
    /// Returns [`StorageError`] when a field is empty, path-like, unsafe, or
    /// inconsistent with the requested security policy.
    pub fn validate(&self) -> Result<(), StorageError> {
        validate_server(&self.server)?;
        validate_component("share", &self.share)?;
        validate_component("username", &self.username)?;
        if self.password.expose_secret().is_empty() {
            return Err(invalid_config("password must not be empty"));
        }
        if let Some(domain) = &self.domain {
            validate_component("domain", domain)?;
        }
        if let Some(prefix) = &self.root_prefix {
            validate_blob_key(prefix)?;
            if prefix.contains(':') {
                return Err(invalid_config(
                    "root prefix must not contain ':', an SMB stream separator",
                ));
            }
        }
        if self.port == 0 {
            return Err(invalid_config("port must be greater than zero"));
        }
        if !self.require_signing {
            return Err(invalid_config(
                "unsigned SMB sessions are not supported; require_signing must be true",
            ));
        }
        if self.connect_timeout.is_zero()
            || self.operation_timeout.is_zero()
            || self.listing_timeout.is_zero()
        {
            return Err(invalid_config("timeouts must be greater than zero"));
        }
        if self.max_listing_depth == 0
            || self.max_listing_entries == 0
            || self.max_listing_bytes == 0
        {
            return Err(invalid_config(
                "listing depth, entry and byte limits must be greater than zero",
            ));
        }
        if self.expected_server_guid.is_some_and(|guid| guid.is_nil()) {
            return Err(invalid_config("expected server GUID must not be nil"));
        }
        if self.max_transfer_concurrency == 0 {
            return Err(invalid_config(
                "max transfer concurrency must be greater than zero",
            ));
        }
        if self.require_encryption && self.min_dialect < SmbDialect::Smb3_0 {
            return Err(invalid_config(
                "SMB3 encryption requires a minimum dialect of SMB 3.0",
            ));
        }
        Ok(())
    }

    fn authenticated_username(&self) -> String {
        match self.domain.as_deref() {
            Some(domain) => format!(r"{domain}\{}", self.username),
            None => self.username.clone(),
        }
    }
}

impl fmt::Debug for SmbStorageConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SmbStorageConfig")
            .field("server", &self.server)
            .field("port", &self.port)
            .field("share", &self.share)
            .field("root_prefix", &self.root_prefix)
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .field("domain", &self.domain)
            .field("min_dialect", &self.min_dialect)
            .field("require_signing", &self.require_signing)
            .field("require_encryption", &self.require_encryption)
            .field("connect_timeout", &self.connect_timeout)
            .field("operation_timeout", &self.operation_timeout)
            .field("max_transfer_concurrency", &self.max_transfer_concurrency)
            .field("expected_server_guid", &self.expected_server_guid)
            .field("max_listing_depth", &self.max_listing_depth)
            .field("max_listing_entries", &self.max_listing_entries)
            .field("listing_timeout", &self.listing_timeout)
            .field("max_listing_bytes", &self.max_listing_bytes)
            .field("portable_keys", &self.portable_keys)
            .finish()
    }
}

/// The host's statement that nothing else modifies the repository tree while
/// [`SmbStorageBackend::sweep_temp_files`] runs.
///
/// The sweep is a maintenance-window operation on a repository tree the host
/// controls. Construct this only when, for the whole sweep, no other party
/// modifies the tree below this backend's root prefix at all: no uploads, no
/// renames or deletions, and no directory or reparse-point changes, from any
/// host or process, through SMB or on the server itself. Never sweep a share
/// where an untrusted party has write access to the repository tree. The
/// sweep's own checks are defence in depth, not a replacement for this: age
/// cannot protect an upload that pauses and resumes, and an SMB client with
/// write access can empty a directory the sweep holds and turn it into a
/// junction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SmbRepositoryQuiesced(());

impl SmbRepositoryQuiesced {
    /// States that, for the whole sweep, no other party modifies the
    /// repository tree: no uploads, renames, deletions, or directory or
    /// reparse-point changes.
    #[must_use]
    pub const fn confirmed_by_host() -> Self {
        Self(())
    }
}

/// What one [`SmbStorageBackend::sweep_temp_files`] call removed and skipped.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct SmbTempSweepReport {
    /// Stale temporary files removed.
    pub removed: usize,
    /// Entries and handles skipped because they are reparse points
    /// (junctions, symbolic links and other links the server reports);
    /// nothing behind them is entered or removed.
    pub skipped_reparse_points: usize,
    /// Stale temporary files skipped because another handle had them open.
    pub skipped_in_use: usize,
    /// Stale temporary files skipped because their size, last-write time or
    /// type changed after enumeration.
    pub skipped_changed: usize,
    /// Directories skipped with everything below them because they could
    /// not be held open as a plain directory without delete sharing: a link
    /// the server refuses to follow, a reparse point, a directory another
    /// client holds with delete access, or one that vanished.
    pub skipped_directories: usize,
    /// Cleanup steps that failed: closing a handle the sweep opened, and
    /// disconnecting the tree, logging off, closing the connection or
    /// stopping the session's runtime at the end. The sweep's dedicated
    /// connection is closed regardless, which makes the server release every
    /// handle it held.
    pub cleanup_failures: usize,
}

/// A failed [`SmbStorageBackend::sweep_temp_files`] call: the first error,
/// and what the sweep had done by then.
///
/// The sweep removes files as it goes, so `report.removed` files stay
/// removed, and `report.cleanup_failures` counts every cleanup step that
/// failed, on the error path too. Converting it into a [`StorageError`]
/// keeps only the error.
#[derive(Debug)]
#[non_exhaustive]
pub struct SmbTempSweepError {
    /// The first failure.
    pub error: StorageError,
    /// What the sweep removed, skipped and failed to clean up before it
    /// stopped.
    pub report: SmbTempSweepReport,
}

impl SmbTempSweepError {
    /// A failure before the sweep touched the share.
    fn before_start(error: StorageError) -> Self {
        Self {
            error,
            report: SmbTempSweepReport::default(),
        }
    }

    /// Whether retrying the sweep may succeed.
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        self.error.is_retryable()
    }
}

impl fmt::Display for SmbTempSweepError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "SMB temporary-file sweep failed after removing {} files, with {} cleanup failures: {}",
            self.report.removed, self.report.cleanup_failures, self.error
        )
    }
}

impl std::error::Error for SmbTempSweepError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

impl From<SmbTempSweepError> for StorageError {
    fn from(error: SmbTempSweepError) -> Self {
        error.error
    }
}

/// Options controlling whether a probe may create the configured root prefix.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SmbProbeOptions {
    /// Create missing root-prefix directories before testing read/write access.
    pub create_prefix: bool,
}

/// Redaction-safe diagnostic result returned by [`SmbStorageBackend::probe`].
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct SmbProbeResult {
    /// Dialect selected by the server.
    pub negotiated_dialect: SmbDialect,
    /// Whether signing is active for the authenticated session.
    pub signing_active: bool,
    /// Whether encryption is required and active for this connection.
    pub encryption_active: bool,
    /// Whether server resolution and connection succeeded.
    pub server_reachable: bool,
    /// Whether authentication and tree connection succeeded.
    pub share_reachable: bool,
    /// Whether the repository prefix could be listed.
    pub prefix_readable: bool,
    /// Whether a random probe file round-tripped and was deleted.
    pub prefix_writable: bool,
    /// Maximum SMB2 READ payload accepted by the negotiated connection.
    pub max_read_size: u32,
    /// Maximum SMB2 WRITE payload accepted by the negotiated connection.
    pub max_write_size: u32,
    /// Maximum SMB2 transaction buffer accepted by the negotiated connection.
    pub max_transact_size: u32,
    /// Conservative payload limit used for each WRITE request by this backend.
    pub write_request_payload_limit: usize,
    /// Server GUID reported during negotiation. Record it in
    /// [`SmbStorageConfig::expected_server_guid`] to pin the server from the
    /// first connection. It is not secret and does not authenticate the server.
    pub server_guid: Uuid,
}

/// Redaction-safe counters for monitoring long-running SMB transfers.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct SmbBackendDiagnostics {
    /// Current client generation. This increases after each successful reconnect.
    pub connection_generation: u64,
    /// Conservative payload limit currently used for each SMB WRITE request.
    pub write_request_payload_limit: usize,
    /// Upload operations currently running.
    pub active_uploads: u64,
    /// Upload operations started since this backend was connected.
    pub uploads_started: u64,
    /// Upload operations completed successfully.
    pub uploads_completed: u64,
    /// Upload operations that failed or were cancelled.
    pub uploads_failed: u64,
    /// Bytes acknowledged by SMB WRITE responses.
    pub bytes_uploaded: u64,
    /// SMB WRITE requests issued.
    pub write_requests: u64,
    /// SMB WRITE responses that acknowledged only part of the request.
    pub partial_write_responses: u64,
    /// Bytes returned by SMB READ responses for blob reads.
    pub bytes_downloaded: u64,
    /// SMB READ requests that returned data for blob reads.
    pub read_requests: u64,
    /// Successful reconnects.
    pub reconnects: u64,
    /// Current number of cached directories known to exist.
    pub directory_cache_entries: usize,
    /// Parent-directory lookups satisfied without a remote CREATE request.
    pub directory_cache_hits: u64,
    /// Parent-directory lookups that required coordination.
    pub directory_cache_misses: u64,
    /// Remote CREATE requests issued for directories.
    pub directory_create_requests: u64,
    /// Directory requests that joined another in-flight creation.
    pub directory_coalesced_waits: u64,
}

#[derive(Default)]
struct SmbDiagnosticCounters {
    active_uploads: AtomicU64,
    uploads_started: AtomicU64,
    uploads_completed: AtomicU64,
    uploads_failed: AtomicU64,
    bytes_uploaded: AtomicU64,
    write_requests: AtomicU64,
    partial_write_responses: AtomicU64,
    bytes_downloaded: AtomicU64,
    read_requests: AtomicU64,
    reconnects: AtomicU64,
    directory_cache_hits: AtomicU64,
    directory_cache_misses: AtomicU64,
    directory_create_requests: AtomicU64,
    directory_coalesced_waits: AtomicU64,
}

#[derive(Clone, Copy, Debug)]
struct SmbConnectionProperties {
    server_guid: Uuid,
    negotiated_dialect: SmbDialect,
    signing_active: bool,
    encryption_active: bool,
    max_read_size: u32,
    max_write_size: u32,
    max_transact_size: u32,
    write_request_payload_limit: usize,
}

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

    /// Removes this backend's stale temporary upload files below the root
    /// prefix and reports what it removed and skipped.
    ///
    /// A write whose process or connection is lost between creating its
    /// temporary file and publishing it leaves the file on the share, hidden
    /// from listings but counting against the share's quota. The sweep walks
    /// the root prefix depth-first within the configured listing limits and
    /// deadline, and removes only files named exactly as this backend names
    /// temporary files, `.<uuid>.uploading` or the `.<name>.<uuid>.uploading`
    /// form of versions before 0.9.0, whose last-write time is at least
    /// `older_than` before the server's current time. Every other name,
    /// including a caller's key that merely ends in `.uploading`, is kept, as
    /// is a file whose server reports no last-write time.
    ///
    /// `quiesced` is the host's statement that, for the whole sweep, no other
    /// party modifies the repository tree; see [`SmbRepositoryQuiesced`].
    /// Never run it on a share where an untrusted party has write access to
    /// the repository tree. Age is measured against the server's clock, read
    /// from a file the sweep creates and removes, never against this host's
    /// clock. The sweep runs on its own SMB connection, owned by a runtime
    /// on a thread of its own. At the end it disconnects the tree, logs off
    /// and closes the connection, counting each step that fails; if it is
    /// cancelled, times out or fails, dropping it stops that runtime, which
    /// closes the socket without needing the caller's runtime to make
    /// progress, so the server releases every handle it held.
    ///
    /// Defence in depth behind that precondition: every directory from the
    /// share root down to the one being processed, root prefix included, is
    /// held open while the sweep works below it, opened as itself with
    /// `FILE_OPEN_REPARSE_POINT`, checked on the handle not to be a reparse
    /// point, and opened without delete sharing. A directory that cannot be
    /// held that way is skipped with everything below it and counted; it is
    /// never opened by path alone. Entries reported as reparse points are
    /// skipped and counted. Immediately before each candidate is opened, the
    /// held parent's handle is asked again whether it has become a reparse
    /// point, and its remaining candidates are skipped if so. Each candidate
    /// is opened exclusively, without following a reparse point, and removed
    /// through that handle, once, only if it is still a plain file with the
    /// size and last-write time enumeration saw.
    ///
    /// What these checks stop: on a server that enforces share modes, other
    /// SMB clients cannot rename, delete or replace a held directory, a file
    /// another handle has open is not removed, and a reported reparse point
    /// is never followed. What they do not stop: an SMB client with write
    /// access can empty a held directory and set a reparse point on it,
    /// after which a candidate path can resolve outside the root (the parent
    /// re-check narrows that window but does not close it), and changes made
    /// on the server's file system outside SMB bypass share modes. A server
    /// that resolves links itself, as Samba does for symbolic links by
    /// default, gives the client nothing to detect.
    ///
    /// Removing the temporary name of a conditional create whose link
    /// outcome was unknown leaves any object linked at its key in place; no
    /// published object is ever removed.
    ///
    /// # Errors
    ///
    /// Returns an [`SmbTempSweepError`] holding a non-retryable
    /// configuration error when `older_than` is less than one hour, a
    /// listing-limit or deadline error when the walk reaches a limit, or the
    /// first failed request's error, with the report of what the sweep had
    /// done by then. The sweep removes files as it goes: files removed before
    /// an error remain removed and are counted in that report, as are cleanup
    /// failures. An error after a removal request may have reached the
    /// server is a non-retryable single-attempt error. The sweep is never
    /// retried internally.
    #[allow(
        clippy::result_large_err,
        reason = "the public sweep error exposes the first failure and partial progress report together"
    )]
    pub async fn sweep_temp_files(
        &self,
        quiesced: SmbRepositoryQuiesced,
        older_than: Duration,
    ) -> Result<SmbTempSweepReport, SmbTempSweepError> {
        self.sweep_with(quiesced, older_than, SweepHooks::none())
            .await
    }

    /// Runs [`Self::sweep_temp_files`], awaiting `barrier` for each
    /// candidate after its directory chain is held and before the candidate
    /// is opened. Test infrastructure only: the barrier lets a test change
    /// the share between enumeration and removal.
    ///
    /// # Errors
    ///
    /// As for [`Self::sweep_temp_files`].
    #[cfg(feature = "smb-sweep-test-hooks")]
    #[allow(
        clippy::result_large_err,
        reason = "the candidate barrier variant returns the same failure and progress report as the public sweep"
    )]
    pub async fn sweep_temp_files_with_barrier(
        &self,
        quiesced: SmbRepositoryQuiesced,
        older_than: Duration,
        barrier: &SmbSweepBarrier,
    ) -> Result<SmbTempSweepReport, SmbTempSweepError> {
        self.sweep_with(
            quiesced,
            older_than,
            SweepHooks {
                barrier,
                close_barrier: None,
            },
        )
        .await
    }

    /// Runs [`Self::sweep_temp_files_with_barrier`], also awaiting
    /// `close_barrier` before each close the sweep sends, after counting it
    /// as unconfirmed. Test infrastructure only: the close barrier can stall
    /// a close past the deadline or fail it.
    ///
    /// # Errors
    ///
    /// As for [`Self::sweep_temp_files`].
    #[cfg(feature = "smb-sweep-test-hooks")]
    #[allow(
        clippy::result_large_err,
        reason = "tests of close failures inspect the first error alongside the report of unconfirmed removals"
    )]
    pub async fn sweep_temp_files_with_hooks(
        &self,
        quiesced: SmbRepositoryQuiesced,
        older_than: Duration,
        barrier: &SmbSweepBarrier,
        close_barrier: &SmbSweepCloseBarrier,
    ) -> Result<SmbTempSweepReport, SmbTempSweepError> {
        self.sweep_with(
            quiesced,
            older_than,
            SweepHooks {
                barrier,
                close_barrier: Some(close_barrier),
            },
        )
        .await
    }

    /// Opens the directory at the root-relative `key` with delete access and
    /// holds it until [`SmbHeldDirectory::release`], as another client could.
    /// Test infrastructure only.
    ///
    /// # Errors
    ///
    /// Returns the open's error.
    #[cfg(feature = "smb-sweep-test-hooks")]
    pub async fn hold_directory_open_for_delete(
        &self,
        key: &str,
    ) -> Result<SmbHeldDirectory, StorageError> {
        let path = self.share_path()?.with_path(&self.mapped_key(key)?);
        let snapshot = self.client_snapshot().await;
        let resource = self
            .with_timeout(
                "hold",
                snapshot.client.create_file(
                    &path,
                    &FileCreateArgs::make_open_existing(
                        DirAccessMask::new()
                            .with_list_directory(true)
                            .with_delete(true)
                            .with_synchronize(true)
                            .into(),
                    ),
                ),
            )
            .await?;
        match resource {
            Resource::Directory(directory) => Ok(SmbHeldDirectory {
                directory,
                timeout: self.inner.config.operation_timeout,
            }),
            other => {
                // Closing an unexpected resource is best-effort cleanup.
                let _ = close_resource(other).await;
                Err(probe_mismatch())
            }
        }
    }

    #[allow(
        clippy::result_large_err,
        reason = "the sweep assembles the first error and accumulated progress for all entry points"
    )]
    async fn sweep_with(
        &self,
        quiesced: SmbRepositoryQuiesced,
        older_than: Duration,
        hooks: SweepHooks<'_>,
    ) -> Result<SmbTempSweepReport, SmbTempSweepError> {
        let SmbRepositoryQuiesced(()) = quiesced;
        if older_than < MIN_TEMP_SWEEP_AGE {
            return Err(SmbTempSweepError::before_start(invalid_config(
                "the temporary-file sweep age must be at least one hour",
            )));
        }
        let limits = ListingLimits::from_config(&self.inner.config);
        // A dedicated session on its own runtime thread: if this future is
        // dropped, times out or fails part-way, dropping the session stops
        // that runtime, which closes the socket, and the server releases
        // every handle the sweep held, whatever state individual closes
        // reached and whether or not the caller's runtime makes progress.
        // The backend's shared connection never holds them.
        let session = SweepSession::connect(self)
            .await
            .map_err(SmbTempSweepError::before_start)?;
        let tally = hooks.tally();
        let mut progress = SweepProgress::default();
        // Boxed so the walk's large state machine lives on the heap, not on
        // the stack of the task that polls the sweep.
        let walked = within_listing_deadline(
            limits.timeout,
            Box::pin(self.sweep_walk(&session, limits, older_than, &hooks, &tally, &mut progress)),
        )
        .await;
        // Release every held directory, innermost first, whatever happened,
        // and count closes that failed; stopping the session releases them
        // anyway.
        while let Some(held) = progress.chain.pop() {
            // The sweep tally already records any close failure.
            let _ = tally
                .confirm_close(
                    &held.share_relative,
                    self.with_timeout("close", held.directory.close()),
                )
                .await;
        }
        let shutdown_failures = session.shutdown().await;
        let mut report = progress.report;
        tally.add_to(&mut report);
        report.cleanup_failures = report.cleanup_failures.saturating_add(shutdown_failures);
        match walked {
            Ok(()) => Ok(report),
            Err(error) => Err(SmbTempSweepError { error, report }),
        }
    }

    /// Walks the root prefix depth-first, holding in `progress.chain` every
    /// directory from the share root to the one being processed, and counts
    /// what it does in `progress.report` as it goes, so the counts survive
    /// an error or the deadline.
    async fn sweep_walk(
        &self,
        session: &SweepSession,
        limits: ListingLimits,
        older_than: Duration,
        hooks: &SweepHooks<'_>,
        tally: &SweepTally<'_>,
        progress: &mut SweepProgress,
    ) -> Result<(), StorageError> {
        let client = session.client();
        let SweepProgress { chain, report } = progress;
        let root = self.inner.config.root_prefix.clone().unwrap_or_default();
        // Hold the share root and every root-prefix component.
        let mut path = String::new();
        let components = root.split('/').filter(|component| !component.is_empty());
        for component in std::iter::once("").chain(components) {
            if !component.is_empty() {
                if !path.is_empty() {
                    path.push('/');
                }
                path.push_str(component);
            }
            match self.hold_directory(client, &path, tally).await? {
                DirectoryHold::Held(directory) => chain.push(HeldDirectory {
                    directory,
                    relative: String::new(),
                    share_relative: path.clone(),
                    entries: Vec::new().into_iter(),
                    depth: 0,
                }),
                // Nothing to sweep below a missing root.
                DirectoryHold::Missing => return Ok(()),
                DirectoryHold::Refused => {
                    report.skipped_directories += 1;
                    return Ok(());
                }
            }
        }
        let server_now = self.server_time(client, tally).await?;
        let source = SmbListingSource {
            backend: self,
            client,
            base: self.share_path()?,
            sweep: Some(tally),
        };
        let mut budget = ListingBudget::new(limits);
        let base_depth = chain.len();
        {
            let top = chain.last_mut().expect("the root is held");
            top.entries = source
                .enumerate(&top.directory, &mut budget)
                .await?
                .into_iter();
        }
        while chain.len() >= base_depth {
            let top = chain.last_mut().expect("the chain is not empty");
            let Some(entry) = top.entries.next() else {
                if chain.len() == base_depth {
                    break;
                }
                let done = chain.pop().expect("a held directory");
                // Counted until confirmed, so a close the deadline cancels
                // stays counted; stopping the session releases the handle.
                // The sweep tally already records any close failure.
                let _ = tally
                    .confirm_close(
                        &done.share_relative,
                        self.with_timeout("close", done.directory.close()),
                    )
                    .await;
                continue;
            };
            let name_len = entry.name.len();
            let child = if top.relative.is_empty() {
                entry.name
            } else {
                format!("{}/{}", top.relative, entry.name)
            };
            let depth = top.depth;
            budget.charge(child.len() - name_len)?;
            if validate_blob_key(&child).is_err() || child.contains(':') {
                continue;
            }
            if child.len() > key_byte_limit(&child) {
                return Err(listing_limit_exceeded(format!(
                    "listing reached a path longer than {MAX_KEY_BYTES} bytes"
                )));
            }
            if entry.directory {
                if depth >= limits.max_depth {
                    return Err(listing_limit_exceeded(format!(
                        "listing exceeded the maximum directory depth of {} at {child:?}",
                        limits.max_depth
                    )));
                }
                let share_relative = match root.is_empty() {
                    true => child.clone(),
                    false => format!("{root}/{child}"),
                };
                match self.hold_directory(client, &share_relative, tally).await? {
                    DirectoryHold::Held(directory) => {
                        let entries = match source.enumerate(&directory, &mut budget).await {
                            Ok(entries) => entries,
                            Err(error) => {
                                // The sweep tally already records any close failure.
                                let _ = tally
                                    .confirm_close(
                                        &share_relative,
                                        self.with_timeout("close", directory.close()),
                                    )
                                    .await;
                                return Err(error);
                            }
                        };
                        chain.push(HeldDirectory {
                            directory,
                            relative: child,
                            share_relative,
                            entries: entries.into_iter(),
                            depth: depth + 1,
                        });
                    }
                    DirectoryHold::Missing | DirectoryHold::Refused => {
                        report.skipped_directories += 1;
                    }
                }
                continue;
            }
            if !is_stale_temp(&child, entry.last_write, server_now, older_than) {
                continue;
            }
            let file = ListedFile {
                key: child,
                last_write: entry.last_write,
                size: entry.size,
            };
            hooks.before_candidate(&file.key, server_now, session).await;
            // Ask the held directory itself, not its path, whether it has
            // become a reparse point since it was opened. This narrows, but
            // does not close, the window in which another client with write
            // access could empty it and turn it into a junction.
            let parent = chain.last_mut().expect("the chain is not empty");
            let basic: FileBasicInformation = self
                .with_timeout("sweep", parent.directory.query_info())
                .await?;
            if basic.file_attributes.reparse_point() {
                parent.entries = Vec::new().into_iter();
                report.skipped_directories += 1;
                continue;
            }
            match self.remove_stale_temp_file(client, &file, tally).await? {
                StaleRemoval::Removed => report.removed += 1,
                StaleRemoval::Gone => {}
                StaleRemoval::InUse => report.skipped_in_use += 1,
                StaleRemoval::Changed => report.skipped_changed += 1,
                StaleRemoval::ReparsePoint => report.skipped_reparse_points += 1,
            }
        }
        Ok(())
    }

    /// Opens the share-relative directory `path` so that it stays the same
    /// directory while held: as itself, never through a reparse point, and
    /// without delete sharing, so a server enforcing share modes refuses to
    /// rename, delete or replace it. The handle is checked not to be a
    /// reparse point. Any directory it cannot hold that way is refused.
    async fn hold_directory(
        &self,
        client: &Client,
        path: &str,
        tally: &SweepTally<'_>,
    ) -> Result<DirectoryHold, StorageError> {
        let target = self.share_path()?.with_path(path);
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
        args.share_access = Some(ShareAccessFlags::new().with_read(true).with_write(true));
        let opened = tokio::time::timeout(
            self.inner.config.operation_timeout,
            client.create_file(&target, &args),
        )
        .await
        .map_err(|_| {
            remote_error(
                StorageProviderErrorKind::Timeout,
                "sweep",
                "operation timed out",
                true,
            )
        })?;
        let resource = match opened {
            Ok(resource) => resource,
            Err(error) => {
                let mapped = map_smb_error("sweep", error);
                return if is_not_found(&mapped) {
                    Ok(DirectoryHold::Missing)
                } else if mapped.is_retryable() {
                    Err(mapped)
                } else {
                    // A sharing violation, access denial, a link the server
                    // refuses or a name that is not a directory.
                    Ok(DirectoryHold::Refused)
                };
            }
        };
        let Resource::Directory(directory) = resource else {
            // The sweep tally already records any close failure.
            let _ = tally
                .confirm_close(path, self.with_timeout("close", close_resource(resource)))
                .await;
            return Ok(DirectoryHold::Refused);
        };
        let directory = Arc::new(directory);
        let basic: Result<FileBasicInformation, _> =
            self.with_timeout("sweep", directory.query_info()).await;
        match basic {
            Ok(basic)
                if holdable_directory(
                    basic.file_attributes.directory(),
                    basic.file_attributes.reparse_point(),
                ) =>
            {
                Ok(DirectoryHold::Held(directory))
            }
            Ok(_) => {
                // The sweep tally already records any close failure.
                let _ = tally
                    .confirm_close(path, self.with_timeout("close", directory.close()))
                    .await;
                Ok(DirectoryHold::Refused)
            }
            Err(error) => {
                // The sweep tally already records any close failure.
                let _ = tally
                    .confirm_close(path, self.with_timeout("close", directory.close()))
                    .await;
                Err(error)
            }
        }
    }

    /// The server's current time: the last-write time the server gives a
    /// file the sweep creates under the root prefix, with a temporary name
    /// listings hide, and removes through the same handle.
    async fn server_time(
        &self,
        client: &Client,
        tally: &SweepTally<'_>,
    ) -> Result<SystemTime, StorageError> {
        let key = temp_file_name();
        let path = self.remote_path(&key)?;
        let resource = self
            .with_timeout(
                "server_time",
                client.create_file(
                    &path,
                    &FileCreateArgs::make_create_new(
                        FileAttributes::new(),
                        CreateOptions::new()
                            .with_non_directory_file(true)
                            .with_open_reparse_point(true),
                    ),
                ),
            )
            .await?;
        let label = self.mapped_key(&key)?;
        let Resource::File(file) = resource else {
            // The sweep tally already records any close failure.
            let _ = tally
                .confirm_close(&label, self.with_timeout("close", close_resource(resource)))
                .await;
            return Err(probe_mismatch());
        };
        let basic: Result<FileBasicInformation, _> =
            self.with_timeout("server_time", file.query_info()).await;
        let is_reparse = basic
            .as_ref()
            .is_ok_and(|info| info.file_attributes.reparse_point());
        let disposed = if is_reparse {
            Ok(())
        } else {
            self.with_timeout(
                "server_time",
                file.set_info(FileDispositionInformation::default()),
            )
            .await
        };
        // A close that fails is counted, and returned when nothing failed
        // before it.
        let closed = tally
            .confirm_close(&label, self.with_timeout("close", file.close()))
            .await;
        let basic = basic?;
        reject_reparse_point("server_time", basic.file_attributes.reparse_point())?;
        disposed?;
        closed?;
        file_time(basic.last_write_time.since_epoch()).ok_or_else(|| {
            remote_error(
                StorageProviderErrorKind::Protocol,
                "server_time",
                "the server reported no time for a new file",
                false,
            )
        })
    }

    /// Removes one stale temporary file through a handle it validated: an
    /// exclusive open of the name itself, never a reparse point's target,
    /// that still shows the size and last-write time enumeration saw. The
    /// removal is never replayed.
    async fn remove_stale_temp_file(
        &self,
        client: &Client,
        file: &ListedFile,
        tally: &SweepTally<'_>,
    ) -> Result<StaleRemoval, StorageError> {
        let path = self.remote_path(&file.key)?;
        let mut args = FileCreateArgs::make_open_existing(
            FileAccessMask::new()
                .with_delete(true)
                .with_file_read_attributes(true),
        );
        args.options = CreateOptions::new()
            .with_open_reparse_point(true)
            .with_non_directory_file(true);
        args.share_access = Some(ShareAccessFlags::new());
        let opened = tokio::time::timeout(
            self.inner.config.operation_timeout,
            client.create_file(&path, &args),
        )
        .await
        .map_err(|_| {
            remote_error(
                StorageProviderErrorKind::Timeout,
                "sweep",
                "operation timed out",
                true,
            )
        })?;
        let resource = match opened {
            Ok(resource) => resource,
            Err(error) => {
                return match smb_status(&error) {
                    Some(status) if status == Status::SharingViolation as u32 => {
                        Ok(StaleRemoval::InUse)
                    }
                    Some(status)
                        if status == Status::ObjectNameNotFound as u32
                            || status == Status::ObjectPathNotFound as u32
                            || status == STATUS_DELETE_PENDING =>
                    {
                        Ok(StaleRemoval::Gone)
                    }
                    Some(STATUS_FILE_IS_A_DIRECTORY) => Ok(StaleRemoval::Changed),
                    _ => Err(map_smb_error("sweep", error)),
                };
            }
        };
        let label = self.mapped_key(&file.key)?;
        let Resource::File(handle) = resource else {
            // The sweep tally already records any close failure.
            let _ = tally
                .confirm_close(&label, self.with_timeout("close", close_resource(resource)))
                .await;
            return Ok(StaleRemoval::Changed);
        };
        let checked = self.check_stale_handle(&handle, file).await;
        let decision = match checked {
            Ok(StaleRemoval::Removed) => self
                .with_timeout(
                    "sweep",
                    handle.set_info(FileDispositionInformation::default()),
                )
                .await
                .map(|()| StaleRemoval::Removed)
                .map_err(StorageError::single_attempt),
            other => other,
        };
        // Every failed close is counted. The file is removed when this handle
        // closes, so after a removal a failed close also leaves the outcome
        // unknown.
        let closed = tally
            .confirm_close(&label, self.with_timeout("close", handle.close()))
            .await;
        match decision {
            Ok(StaleRemoval::Removed) => closed
                .map(|()| StaleRemoval::Removed)
                .map_err(StorageError::single_attempt),
            other => other,
        }
    }

    /// Decides from an open handle whether the file is still the stale
    /// temporary file enumeration saw.
    async fn check_stale_handle(
        &self,
        handle: &File,
        file: &ListedFile,
    ) -> Result<StaleRemoval, StorageError> {
        let basic: FileBasicInformation = self.with_timeout("sweep", handle.query_info()).await?;
        let standard: FileStandardInformation =
            self.with_timeout("sweep", handle.query_info()).await?;
        Ok(stale_handle_decision(
            file,
            &HandleFacts {
                reparse_point: basic.file_attributes.reparse_point(),
                directory: bool::from(standard.directory) || basic.file_attributes.directory(),
                size: standard.end_of_file,
                last_write: file_time(basic.last_write_time.since_epoch()),
            },
        ))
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
        let outcome = match write_stream_to_writer(
            &writer,
            body,
            request_limit,
            &self.inner.diagnostics,
            Some(key),
        )
        .await
        {
            Ok(outcome) => outcome,
            Err(error) => {
                if error.is_retryable() {
                    self.recover_connection(generation).await;
                }
                cleanup.cleanup().await;
                tracing::warn!(
                    target: "graphql_orm_storage::smb",
                    event = "upload_failed",
                    key,
                    error_kind = ?provider_error_kind(&error),
                );
                return Err(error);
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

    /// Lists every key once. One `listing_timeout` deadline covers both
    /// attempts and the reconnect between them.
    async fn collect_keys(&self, prefix: &str) -> Result<Vec<String>, StorageError> {
        let mut keys: Vec<String> = self
            .collect_files(prefix)
            .await?
            .into_iter()
            .map(|file| file.key)
            .filter(|key| !is_temp_key(key))
            .collect();
        keys.sort();
        Ok(keys)
    }

    /// Lists every file once, temporary files included, within one
    /// `listing_timeout` deadline.
    async fn collect_files(&self, prefix: &str) -> Result<Vec<ListedFile>, StorageError> {
        let limits = ListingLimits::from_config(&self.inner.config);
        within_listing_deadline(
            limits.timeout,
            retry_listing_once(|| self.collect_files_attempt(limits, prefix)),
        )
        .await
    }

    async fn collect_files_attempt(
        &self,
        limits: ListingLimits,
        prefix: &str,
    ) -> Result<Vec<ListedFile>, StorageError> {
        let snapshot = self.client_snapshot().await;
        match self
            .collect_files_once(&snapshot.client, limits, prefix)
            .await
        {
            Err(error) if error.is_retryable() => {
                self.reconnect_after(snapshot.generation).await?;
                Err(error)
            }
            other => other,
        }
    }

    async fn collect_page(
        &self,
        prefix: &str,
        position: &ListingContinuation,
        limit: usize,
    ) -> Result<Vec<String>, StorageError> {
        let limits = ListingLimits::from_config(&self.inner.config);
        let base = self.share_path()?;
        let root = self.inner.config.root_prefix.as_deref().unwrap_or_default();
        within_listing_deadline(
            limits.timeout,
            retry_listing_once(|| async {
                let snapshot = self.client_snapshot().await;
                let source = SmbListingSource {
                    backend: self,
                    client: &snapshot.client,
                    base: base.clone(),
                    sweep: None,
                };
                let result =
                    walk_listing_page(&source, root, prefix, &position.after, limit, limits).await;
                if result.as_ref().is_err_and(StorageError::is_retryable) {
                    self.reconnect_after(snapshot.generation).await?;
                }
                result
            }),
        )
        .await
    }

    async fn collect_files_once(
        &self,
        client: &Client,
        limits: ListingLimits,
        prefix: &str,
    ) -> Result<Vec<ListedFile>, StorageError> {
        let source = SmbListingSource {
            backend: self,
            client,
            base: self.share_path()?,
            sweep: None,
        };
        let root = self.inner.config.root_prefix.clone().unwrap_or_default();
        walk_listing_files(&source, root, prefix, limits).await
    }
}

/// Resource bounds for one recursive listing. A listing that reaches a bound
/// fails; it never returns a partial result.
#[derive(Clone, Copy, Debug)]
struct ListingLimits {
    max_depth: usize,
    max_entries: usize,
    max_bytes: usize,
    timeout: Duration,
}

impl ListingLimits {
    fn from_config(config: &SmbStorageConfig) -> Self {
        Self {
            max_depth: config.max_listing_depth,
            max_entries: config.max_listing_entries,
            max_bytes: config.max_listing_bytes,
            timeout: config.listing_timeout,
        }
    }
}

/// Counts what one listing has enumerated and accumulated against its limits.
#[derive(Debug)]
struct ListingBudget {
    max_entries: usize,
    entries: usize,
    max_bytes: usize,
    bytes: usize,
}

impl ListingBudget {
    fn new(limits: ListingLimits) -> Self {
        Self {
            max_entries: limits.max_entries,
            entries: 0,
            max_bytes: limits.max_bytes,
            bytes: 0,
        }
    }

    /// Records one enumerated entry and the bytes of its name, failing once
    /// a limit is exceeded or the name is longer than a valid component.
    fn record_entry(&mut self, name: &str) -> Result<(), StorageError> {
        self.entries += 1;
        if self.entries > self.max_entries {
            return Err(listing_limit_exceeded(format!(
                "listing enumerated more than {} entries",
                self.max_entries
            )));
        }
        if name.encode_utf16().count() > MAX_NAME_UTF16_UNITS {
            return Err(listing_limit_exceeded(format!(
                "listing returned a name longer than {MAX_NAME_UTF16_UNITS} UTF-16 code units"
            )));
        }
        self.charge(name.len().saturating_add(LISTED_PATH_OVERHEAD))
    }

    /// Charges bytes the listing holds, failing once the budget is exceeded.
    /// The charge is cumulative and never released, so it is conservative.
    fn charge(&mut self, bytes: usize) -> Result<(), StorageError> {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > self.max_bytes {
            return Err(listing_limit_exceeded(format!(
                "listing accumulated more than {} bytes of names",
                self.max_bytes
            )));
        }
        Ok(())
    }
}

/// One enumerated directory entry, excluding `.` and `..`.
#[derive(Debug)]
struct ListedEntry {
    name: String,
    directory: bool,
    /// The server's last-write time, when it reported one.
    last_write: Option<SystemTime>,
    /// The file's size as enumerated.
    size: u64,
}

/// One file a listing walk returned, with its root-relative key.
#[derive(Clone, Debug)]
struct ListedFile {
    key: String,
    last_write: Option<SystemTime>,
    size: u64,
}

/// What one sweep walk skipped and failed to clean up, counted while the
/// walk runs, from shared references. It outlives the walk, so its counts
/// survive an error, the deadline or cancellation of the walk.
#[derive(Default)]
struct SweepTally<'h> {
    reparse_points: AtomicU64,
    cleanup_failures: AtomicU64,
    /// Test-only fault injection for closes.
    #[cfg(feature = "smb-sweep-test-hooks")]
    close_barrier: Option<&'h SmbSweepCloseBarrier>,
    #[cfg(not(feature = "smb-sweep-test-hooks"))]
    _hooks: std::marker::PhantomData<&'h ()>,
}

impl SweepTally<'_> {
    fn cleanup_failed(&self) {
        self.cleanup_failures.fetch_add(1, Ordering::Relaxed);
    }

    /// Awaits `close` of the share-relative `path`, counting it as a cleanup
    /// failure until it is confirmed. The count is taken before the close is
    /// awaited and cleared only when it succeeds, so a close that fails, times
    /// out, or is cancelled while awaited, as when the sweep's deadline
    /// expires, stays counted.
    async fn confirm_close<E>(
        &self,
        path: &str,
        close: impl std::future::Future<Output = Result<(), E>>,
    ) -> Result<(), E>
    where
        E: From<StorageError>,
    {
        self.cleanup_failed();
        #[cfg(feature = "smb-sweep-test-hooks")]
        if let Some(barrier) = self.close_barrier {
            let outcome = barrier(SmbSweepClose {
                path: path.to_string(),
            })
            .await;
            if outcome == SmbSweepCloseOutcome::Fail {
                return Err(E::from(remote_error(
                    StorageProviderErrorKind::ConnectionLost,
                    "close",
                    "close failed by the test barrier",
                    true,
                )));
            }
        }
        #[cfg(not(feature = "smb-sweep-test-hooks"))]
        let _ = path;
        // Boxed: a close future is large, and the sweep awaits one at many
        // depths of its state machine.
        let closed = Box::pin(close).await;
        if closed.is_ok() {
            self.cleanup_failures.fetch_sub(1, Ordering::Relaxed);
        }
        closed
    }

    fn add_to(&self, report: &mut SmbTempSweepReport) {
        let count = |counter: &AtomicU64| {
            usize::try_from(counter.load(Ordering::Relaxed)).unwrap_or(usize::MAX)
        };
        report.skipped_reparse_points = report
            .skipped_reparse_points
            .saturating_add(count(&self.reparse_points));
        report.cleanup_failures = report
            .cleanup_failures
            .saturating_add(count(&self.cleanup_failures));
    }
}

/// What a sweep holds and has done so far; it outlives the walk, so an
/// error or the deadline keeps both.
#[derive(Default)]
struct SweepProgress {
    chain: Vec<HeldDirectory>,
    report: SmbTempSweepReport,
}

/// One directory the sweep holds while it works below it.
struct HeldDirectory {
    directory: Arc<Directory>,
    /// Root-relative path; empty for the root and its ancestors.
    relative: String,
    /// Share-relative path, as held.
    share_relative: String,
    /// Entries not yet processed.
    entries: std::vec::IntoIter<ListedEntry>,
    depth: usize,
}

/// The outcome of holding one directory for the sweep.
enum DirectoryHold {
    Held(Arc<Directory>),
    Missing,
    /// It could not be held as a plain directory without delete sharing.
    Refused,
}

/// Whether a handle may be held as a sweep directory: a directory, and not a
/// reparse point such as a junction or symbolic link.
fn holdable_directory(directory: bool, reparse_point: bool) -> bool {
    directory && !reparse_point
}

/// A sweep candidate, handed to the test-only barrier before it is opened.
#[cfg(feature = "smb-sweep-test-hooks")]
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct SmbSweepCandidate {
    /// Root-relative key of the temporary file.
    pub key: String,
    /// The server's current time the sweep measures age against.
    pub server_now: SystemTime,
    /// Stops the sweep's dedicated session, as a lost connection would.
    pub session: SmbSweepSessionSeverer,
}

/// A close the sweep is about to send, handed to the test-only close
/// barrier after it is counted as unconfirmed.
#[cfg(feature = "smb-sweep-test-hooks")]
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct SmbSweepClose {
    /// Share-relative path of the handle being closed.
    pub path: String,
}

/// What the test-only close barrier lets a close do.
#[cfg(feature = "smb-sweep-test-hooks")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SmbSweepCloseOutcome {
    /// Send the close.
    Proceed,
    /// Fail the close without sending it, as a lost response would.
    Fail,
}

/// A test-only barrier the sweep awaits before each close it sends.
#[cfg(feature = "smb-sweep-test-hooks")]
pub type SmbSweepCloseBarrier = dyn Fn(
        SmbSweepClose,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = SmbSweepCloseOutcome> + Send>>
    + Send
    + Sync;

/// A test-only barrier the sweep awaits for each candidate.
#[cfg(feature = "smb-sweep-test-hooks")]
pub type SmbSweepBarrier = dyn Fn(SmbSweepCandidate) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
    + Send
    + Sync;

/// Observation points of one sweep: a barrier with the test-only feature,
/// nothing otherwise.
#[cfg(feature = "smb-sweep-test-hooks")]
struct SweepHooks<'a> {
    barrier: &'a SmbSweepBarrier,
    close_barrier: Option<&'a SmbSweepCloseBarrier>,
}

#[cfg(not(feature = "smb-sweep-test-hooks"))]
struct SweepHooks<'a> {
    _none: std::marker::PhantomData<&'a ()>,
}

impl SweepHooks<'_> {
    #[cfg(not(feature = "smb-sweep-test-hooks"))]
    fn none() -> Self {
        Self {
            _none: std::marker::PhantomData,
        }
    }

    #[cfg(feature = "smb-sweep-test-hooks")]
    fn none() -> Self {
        static NONE: fn(
            SmbSweepCandidate,
        )
            -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> =
            |_| Box::pin(async {});
        Self {
            barrier: &NONE,
            close_barrier: None,
        }
    }

    /// A tally that applies this sweep's close barrier.
    #[cfg(feature = "smb-sweep-test-hooks")]
    fn tally(&self) -> SweepTally<'_> {
        SweepTally {
            close_barrier: self.close_barrier,
            ..SweepTally::default()
        }
    }

    #[cfg(not(feature = "smb-sweep-test-hooks"))]
    fn tally(&self) -> SweepTally<'_> {
        SweepTally::default()
    }

    /// Runs before a candidate is opened.
    #[cfg(feature = "smb-sweep-test-hooks")]
    async fn before_candidate(&self, key: &str, server_now: SystemTime, session: &SweepSession) {
        (self.barrier)(SmbSweepCandidate {
            key: key.to_string(),
            server_now,
            session: session.severer(),
        })
        .await;
    }

    #[cfg(not(feature = "smb-sweep-test-hooks"))]
    #[allow(clippy::unused_async)]
    async fn before_candidate(&self, _key: &str, _server_now: SystemTime, _session: &SweepSession) {
    }
}

/// Locks a mutex, ignoring poisoning: the guarded values stay valid.
fn lock_ignoring_poison<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The stop control shared by a [`SessionRuntime`] and the test-only sever
/// hook. The runtime thread never holds it, so dropping every holder, as a
/// cancelled [`SessionRuntime::start`] does, also stops the thread.
struct SessionControl {
    /// Sending, or dropping, this ends the runtime thread.
    stop: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

impl SessionControl {
    /// Asks the runtime thread to stop. It never waits.
    fn stop(&self) {
        if let Some(stop) = lock_ignoring_poison(&self.stop).take() {
            // The runtime has already stopped if the receiver is gone.
            let _ = stop.send(());
        }
    }
}

/// The session's client, which the runtime thread drops inside the runtime
/// before stopping it, because the vendored client's drop handlers spawn
/// tasks on the current runtime.
type SessionClientSlot = Arc<std::sync::Mutex<Option<Arc<Client>>>>;

/// A current-thread Tokio runtime on a thread of its own, which owns the
/// sweep session's socket.
///
/// The vendored client spawns the tasks that own its socket on the runtime
/// it connects from, so the session connects from this runtime. Stopping it
/// drops those tasks, which closes the socket, and the server then releases
/// every handle the session held. It stops when [`SessionRuntime::stop`] is
/// called or the guard is dropped; that happens on its own thread and needs
/// no progress from the caller's runtime, nor a caller runtime at all.
struct SessionRuntime {
    handle: tokio::runtime::Handle,
    control: Arc<SessionControl>,
    client: SessionClientSlot,
    /// Completes once the runtime has been dropped and the socket closed.
    stopped: Option<tokio::sync::oneshot::Receiver<()>>,
}

impl SessionRuntime {
    async fn start() -> Result<Self, StorageError> {
        let unavailable = || {
            remote_error(
                StorageProviderErrorKind::Connectivity,
                "connect",
                "the sweep's session runtime could not start",
                true,
            )
        };
        let (stop, stop_requested) = tokio::sync::oneshot::channel::<()>();
        let control = Arc::new(SessionControl {
            stop: std::sync::Mutex::new(Some(stop)),
        });
        let client = SessionClientSlot::default();
        let (started, handle) = tokio::sync::oneshot::channel();
        let (stopped_tx, stopped) = tokio::sync::oneshot::channel();
        let thread_client = Arc::clone(&client);
        // The runtime is built and dropped on its own thread: dropping a
        // runtime inside an asynchronous context panics.
        std::thread::Builder::new()
            .name("graphql-orm-storage-smb-sweep".to_string())
            .spawn(move || {
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                if started.send(runtime.handle().clone()).is_err() {
                    return;
                }
                runtime.block_on(async {
                    // Dropping the stop sender requests shutdown too.
                    let _ = stop_requested.await;
                });
                {
                    let _entered = runtime.enter();
                    drop(lock_ignoring_poison(&thread_client).take());
                }
                drop(runtime);
                // A cancelled shutdown waiter no longer needs confirmation.
                let _ = stopped_tx.send(());
            })
            .map_err(|_| unavailable())?;
        let handle = handle.await.map_err(|_| unavailable())?;
        Ok(Self {
            handle,
            control,
            client,
            stopped: Some(stopped),
        })
    }

    /// Lets the runtime thread drop the client, inside the runtime, when it
    /// stops.
    fn adopt(&self, client: Arc<Client>) {
        *lock_ignoring_poison(&self.client) = Some(client);
    }

    fn stop(&self) {
        self.control.stop();
    }

    /// Stops the runtime and waits, at most `timeout`, until its socket is
    /// closed. Returns whether it was.
    async fn stop_and_wait(&mut self, timeout: Duration) -> bool {
        self.stop();
        match self.stopped.take() {
            Some(stopped) => matches!(tokio::time::timeout(timeout, stopped).await, Ok(Ok(()))),
            None => false,
        }
    }
}

impl Drop for SessionRuntime {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The sweep's own SMB session, on its own connection and
/// [`SessionRuntime`].
///
/// [`SweepSession::shutdown`] disconnects the tree, logs off and closes the
/// connection in order and counts every step that fails. Dropping the
/// session, including dropping a `shutdown` that has not finished, as when
/// the sweep is cancelled, times out or fails, stops its runtime, which
/// closes the socket without waiting for the caller's runtime.
struct SweepSession {
    // Declared before `runtime`, so it is dropped first and the runtime
    // thread drops the last reference.
    client: Option<Arc<Client>>,
    share: UncPath,
    server: String,
    timeout: Duration,
    runtime: SessionRuntime,
}

impl SweepSession {
    async fn connect(backend: &SmbStorageBackend) -> Result<Self, StorageError> {
        let runtime = SessionRuntime::start().await?;
        let config = Arc::clone(&backend.inner.config);
        let server_guid = backend.inner.server_guid;
        let connected = runtime
            .handle
            .spawn(async move { connect_client(&config, 0, Some(server_guid)).await })
            .await
            .map_err(|_| {
                remote_error(
                    StorageProviderErrorKind::ConnectionLost,
                    "connect",
                    "the sweep's session stopped while connecting",
                    true,
                )
            })??;
        runtime.adopt(Arc::clone(&connected.client));
        Ok(Self {
            client: Some(connected.client),
            share: backend.share_path()?,
            server: backend.inner.config.server.clone(),
            timeout: backend.inner.config.operation_timeout,
            runtime,
        })
    }

    fn client(&self) -> &Client {
        self.client
            .as_deref()
            .expect("the client is present until shutdown")
    }

    /// Disconnects the tree, logs off, closes the connection and stops the
    /// runtime, each bounded by the operation timeout. Returns how many of
    /// those steps failed; the runtime is stopped whatever happened.
    async fn shutdown(mut self) -> usize {
        let timeout = self.timeout;
        let succeeded = |outcome: Result<Result<(), smb::Error>, tokio::time::error::Elapsed>| {
            matches!(outcome, Ok(Ok(())))
        };
        let mut failures = 0;
        if let Some(client) = self.client.take() {
            let tree = match tokio::time::timeout(timeout, client.get_tree(&self.share)).await {
                Ok(Ok(tree)) => succeeded(tokio::time::timeout(timeout, tree.disconnect()).await),
                _ => false,
            };
            let session = match tokio::time::timeout(timeout, client.get_session(&self.share)).await
            {
                Ok(Ok(session)) => succeeded(tokio::time::timeout(timeout, session.logoff()).await),
                _ => false,
            };
            let connection =
                match tokio::time::timeout(timeout, client.get_connection(&self.server)).await {
                    Ok(Ok(connection)) => {
                        succeeded(tokio::time::timeout(timeout, connection.close()).await)
                    }
                    _ => false,
                };
            failures += [tree, session, connection]
                .into_iter()
                .filter(|ok| !ok)
                .count();
        }
        if !self.runtime.stop_and_wait(timeout).await {
            failures += 1;
        }
        failures
    }

    /// Test-only: a handle that stops this session's runtime, as a lost
    /// connection would.
    #[cfg(feature = "smb-sweep-test-hooks")]
    fn severer(&self) -> SmbSweepSessionSeverer {
        SmbSweepSessionSeverer {
            control: Arc::clone(&self.runtime.control),
        }
    }
}

/// Stops a running sweep's dedicated session, as a lost connection would.
/// Test infrastructure only.
#[cfg(feature = "smb-sweep-test-hooks")]
#[derive(Clone)]
pub struct SmbSweepSessionSeverer {
    control: Arc<SessionControl>,
}

#[cfg(feature = "smb-sweep-test-hooks")]
impl SmbSweepSessionSeverer {
    /// Stops the sweep session's runtime, which closes its socket. Requests
    /// the sweep sends afterwards fail.
    pub fn sever(&self) {
        self.control.stop();
    }
}

#[cfg(feature = "smb-sweep-test-hooks")]
impl fmt::Debug for SmbSweepSessionSeverer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SmbSweepSessionSeverer")
    }
}

/// A directory held open with delete access by test infrastructure.
#[cfg(feature = "smb-sweep-test-hooks")]
pub struct SmbHeldDirectory {
    directory: Directory,
    timeout: Duration,
}

#[cfg(feature = "smb-sweep-test-hooks")]
impl SmbHeldDirectory {
    /// Closes the handle.
    ///
    /// # Errors
    ///
    /// Returns the close's error, or a timeout.
    pub async fn release(self) -> Result<(), StorageError> {
        match tokio::time::timeout(self.timeout, self.directory.close()).await {
            Ok(result) => result.map_err(|error| map_smb_error("close", error)),
            Err(_) => Err(remote_error(
                StorageProviderErrorKind::Timeout,
                "close",
                "operation timed out",
                true,
            )),
        }
    }
}

/// What the sweep did with one candidate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StaleRemoval {
    Removed,
    /// Already gone when opened.
    Gone,
    InUse,
    Changed,
    ReparsePoint,
}

/// What an open handle reports about a sweep candidate.
#[derive(Debug)]
struct HandleFacts {
    reparse_point: bool,
    directory: bool,
    size: u64,
    last_write: Option<SystemTime>,
}

/// Removes a candidate only if its handle still shows the plain file, size
/// and last-write time that enumeration saw.
fn stale_handle_decision(file: &ListedFile, facts: &HandleFacts) -> StaleRemoval {
    if facts.reparse_point {
        StaleRemoval::ReparsePoint
    } else if facts.directory
        || facts.size != file.size
        || facts.last_write.is_none()
        || facts.last_write != file.last_write
    {
        StaleRemoval::Changed
    } else {
        StaleRemoval::Removed
    }
}

/// Enumerates single directories for [`walk_listing`].
#[async_trait]
trait ListingSource: Sync {
    /// Lists the share-relative `path`, recording each entry in `budget` as
    /// it is enumerated. Returns `None` for a path the listing may skip (see
    /// [`listing_open_failure`]).
    async fn list_directory(
        &self,
        path: &str,
        discovered: bool,
        budget: &mut ListingBudget,
    ) -> Result<Option<Vec<ListedEntry>>, StorageError>;
}

/// Bounds a listing, including any retry, by one overall deadline. Running
/// out of time is not retryable: a listing that cannot finish in time would
/// not finish on a retry either.
async fn within_listing_deadline<T>(
    timeout: Duration,
    listing: impl std::future::Future<Output = Result<T, StorageError>>,
) -> Result<T, StorageError> {
    tokio::time::timeout(timeout, listing).await.map_err(|_| {
        remote_error(
            StorageProviderErrorKind::Timeout,
            "list",
            format!(
                "listing did not complete within {timeout:?}; refusing to return a partial listing"
            ),
            false,
        )
    })?
}

/// Runs `attempt` again once if it fails with a retryable error.
async fn retry_listing_once<T, F, Fut>(mut attempt: F) -> Result<T, StorageError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, StorageError>>,
{
    match attempt().await {
        Err(error) if error.is_retryable() => attempt().await,
        other => other,
    }
}

/// Walks the tree under the share-relative `root` within `limits`, returning
/// file keys relative to `root`. Only directories that can hold a key
/// starting with `prefix` are entered, and only such files are returned.
#[cfg(test)]
async fn walk_listing<S: ListingSource>(
    source: &S,
    root: String,
    prefix: &str,
    limits: ListingLimits,
) -> Result<Vec<String>, StorageError> {
    Ok(walk_listing_files(source, root, prefix, limits)
        .await?
        .into_iter()
        .map(|file| file.key)
        .collect())
}

/// Walks as [`walk_listing`] does, returning each file's last-write time too.
async fn walk_listing_files<S: ListingSource>(
    source: &S,
    root: String,
    prefix: &str,
    limits: ListingLimits,
) -> Result<Vec<ListedFile>, StorageError> {
    let mut budget = ListingBudget::new(limits);
    let mut stack = vec![(String::new(), 0_usize)];
    let mut files = Vec::new();
    while let Some((directory, depth)) = stack.pop() {
        let children = listing_children(&mut budget, source, &root, &directory, prefix).await?;
        for (key, entry) in children {
            if entry.directory {
                check_listing_depth(limits, depth, &key)?;
                stack.push((key, depth + 1));
            } else {
                files.push(ListedFile {
                    key,
                    last_write: entry.last_write,
                    size: entry.size,
                });
            }
        }
    }
    Ok(files)
}

async fn listing_children(
    budget: &mut ListingBudget,
    source: &impl ListingSource,
    root: &str,
    directory: &str,
    prefix: &str,
) -> Result<Vec<(String, ListedEntry)>, StorageError> {
    let path = match (root.is_empty(), directory.is_empty()) {
        (true, _) => directory.to_string(),
        (false, true) => root.to_string(),
        (false, false) => format!("{root}/{directory}"),
    };
    let Some(entries) = source
        .list_directory(&path, !directory.is_empty(), budget)
        .await?
    else {
        return Ok(Vec::new());
    };
    let mut children = Vec::new();
    for mut entry in entries {
        let name = std::mem::take(&mut entry.name);
        let key = if directory.is_empty() {
            name
        } else {
            budget.charge(directory.len() + 1)?;
            format!("{directory}/{name}")
        };
        if !may_hold_prefix(&key, entry.directory, prefix) {
            continue;
        }
        // Unaddressable paths cannot contain an addressable key.
        if validate_blob_key(&key).is_err() || key.contains(':') {
            continue;
        }
        // Temporary upload paths may be longer than their target keys.
        if key.len() > key_byte_limit(&key) {
            return Err(listing_limit_exceeded(format!(
                "listing reached a path longer than {MAX_KEY_BYTES} bytes"
            )));
        }
        children.push((key, entry));
    }
    Ok(children)
}

fn check_listing_depth(
    limits: ListingLimits,
    depth: usize,
    child: &str,
) -> Result<(), StorageError> {
    if depth >= limits.max_depth {
        return Err(listing_limit_exceeded(format!(
            "listing exceeded the maximum directory depth of {} at {child:?}",
            limits.max_depth
        )));
    }
    Ok(())
}

/// Returns up to `limit + 1` keys, using the extra key to detect continuation.
/// Each directory's entries are unsorted on the wire, so read that directory
/// once and sort its children before descending. Order directories by their
/// key plus '/' so e.g. 'a-b' comes before every key below 'a/'.
async fn walk_listing_page(
    source: &impl ListingSource,
    root: &str,
    prefix: &str,
    after: &str,
    limit: usize,
    limits: ListingLimits,
) -> Result<Vec<String>, StorageError> {
    let mut budget = ListingBudget::new(limits);
    let mut stack = vec![(String::new(), true, 0_usize)];
    let mut keys = Vec::new();
    while let Some((mut order, directory, depth)) = stack.pop() {
        if !directory {
            keys.push(order);
            if keys.len() > limit {
                break;
            }
            continue;
        }
        if !order.is_empty() {
            order.pop(); // Strip the ordering slash.
            check_listing_depth(limits, depth - 1, &order)?;
        }
        let mut children = listing_children(&mut budget, source, root, &order, prefix)
            .await?
            .into_iter()
            .filter_map(|(mut key, entry)| {
                if entry.directory {
                    key.push('/');
                    // Ancestors of the cursor may still contain later keys.
                    if key.as_str() < after && !after.starts_with(&key) {
                        return None;
                    }
                } else if key.as_str() <= after || is_temp_key(&key) {
                    return None;
                }
                Some((key, entry.directory, depth + 1))
            })
            .collect::<Vec<_>>();
        children.sort_unstable_by(|left, right| right.0.cmp(&left.0));
        stack.extend(children);
    }
    Ok(keys)
}

/// Whether the root-relative `path` can hold keys starting with `prefix`: a
/// file whose key starts with it, or a directory whose keys can. A directory
/// can when its path with a trailing `/` and the prefix agree up to the
/// shorter of the two.
fn may_hold_prefix(path: &str, directory: bool, prefix: &str) -> bool {
    if !directory {
        return path.starts_with(prefix);
    }
    let directory = format!("{path}/");
    directory.starts_with(prefix) || prefix.starts_with(&directory)
}

/// Validates a caller's key: a safe relative key no longer than
/// [`MAX_KEY_BYTES`], whose every component fits [`MAX_NAME_UTF16_UNITS`],
/// and whose name is not a temporary upload name. A key this backend could not
/// list back is never written.
fn check_key(key: &str) -> Result<(), StorageError> {
    check_key_within(key, MAX_KEY_BYTES)?;
    if is_temp_key(key) {
        return Err(StorageError::InvalidStorageKey {
            key: key.to_string(),
        });
    }
    Ok(())
}

/// Also refuses `:` in any component: Windows servers, and Samba with
/// `streams_xattr`, treat it as an alternate data stream separator, so `a:b`
/// would open stream `b` of the file `a`.
fn check_key_within(key: &str, max_bytes: usize) -> Result<(), StorageError> {
    validate_blob_key(key)?;
    if key.contains(':')
        || key.len() > max_bytes
        || key
            .split('/')
            .any(|component| component.encode_utf16().count() > MAX_NAME_UTF16_UNITS)
    {
        return Err(StorageError::InvalidStorageKey {
            key: key.to_string(),
        });
    }
    Ok(())
}

/// The longest key a path may have: a temporary upload name may exceed
/// [`MAX_KEY_BYTES`] by its fixed name, for a target key at the limit.
fn key_byte_limit(key: &str) -> usize {
    if is_temp_key(key) {
        MAX_KEY_BYTES + TEMP_KEY_EXTRA_BYTES
    } else {
        MAX_KEY_BYTES
    }
}

/// Maps a blob key below the root prefix, after the checks of [`check_key`].
fn map_key(root_prefix: Option<&str>, key: &str) -> Result<String, StorageError> {
    check_key_within(key, key_byte_limit(key))?;
    Ok(match root_prefix {
        Some(prefix) => format!("{prefix}/{key}"),
        None => key.to_string(),
    })
}

fn listing_limit_exceeded(reason: String) -> StorageError {
    remote_error(
        StorageProviderErrorKind::Protocol,
        "list",
        format!("{reason}; refusing to return a partial listing"),
        false,
    )
}

/// Position and counters in a chain of `list_blobs_page` calls.
#[derive(Debug, Default, PartialEq, Eq)]
struct ListingContinuation {
    pages: u64,
    returned: u64,
    after: String,
}

impl ListingContinuation {
    fn parse(token: &str) -> Result<Self, StorageError> {
        let invalid = || StorageError::PreconditionFailed {
            key: String::new(),
            condition: "continuation token was not issued by this SMB backend".to_string(),
        };
        let rest = token
            .strip_prefix(CONTINUATION_PREFIX)
            .ok_or_else(invalid)?;
        let mut parts = rest.splitn(3, ':');
        let pages = parts
            .next()
            // A malformed counter returns the invalid continuation error.
            .and_then(|v| v.parse().ok())
            .ok_or_else(invalid)?;
        let returned = parts
            .next()
            // A malformed counter returns the invalid continuation error.
            .and_then(|v| v.parse().ok())
            .ok_or_else(invalid)?;
        let after = parts.next().ok_or_else(invalid)?;
        if after.len() > MAX_KEY_BYTES {
            return Err(invalid());
        }
        let after = after.to_string();
        Ok(Self {
            pages,
            returned,
            after,
        })
    }

    /// The number of the page this position continues to, failing once the
    /// chain has used [`MAX_LISTING_PAGES`].
    fn next_page(&self) -> Result<u64, StorageError> {
        let pages = self.pages.saturating_add(1);
        if pages > MAX_LISTING_PAGES {
            return Err(listing_limit_exceeded(format!(
                "paged listing exceeded {MAX_LISTING_PAGES} pages; use list_blobs to list once"
            )));
        }
        Ok(pages)
    }

    fn encode(&self) -> String {
        format!(
            "{CONTINUATION_PREFIX}{}:{}:{}",
            self.pages, self.returned, self.after
        )
    }
}

/// A chain fails once it has returned more keys than one listing may
/// enumerate, even if the server adds names between pages.
fn finish_listing_page(
    position: &ListingContinuation,
    pages: u64,
    mut keys: Vec<String>,
    limit: usize,
    max_entries: usize,
) -> Result<BlobListPage, StorageError> {
    let more = keys.len() > limit;
    keys.truncate(limit);
    let returned = position.returned.saturating_add(keys.len() as u64);
    if returned > max_entries as u64 {
        return Err(listing_limit_exceeded(format!(
            "paged listing returned more than {max_entries} keys"
        )));
    }
    let next_continuation = keys.last().filter(|_| more).map(|last| {
        ListingContinuation {
            pages,
            returned,
            after: last.clone(),
        }
        .encode()
    });
    Ok(BlobListPage {
        keys,
        next_continuation,
    })
}

struct SmbListingSource<'a> {
    backend: &'a SmbStorageBackend,
    client: &'a Client,
    base: UncPath,
    /// Set for a temporary-file sweep: enumeration skips and counts entries
    /// the server reports as reparse points.
    sweep: Option<&'a SweepTally<'a>>,
}

#[async_trait]
impl ListingSource for SmbListingSource<'_> {
    async fn list_directory(
        &self,
        directory_path: &str,
        discovered: bool,
        budget: &mut ListingBudget,
    ) -> Result<Option<Vec<ListedEntry>>, StorageError> {
        let target = self.base.clone().with_path(directory_path);
        let resource = match self
            .backend
            .with_timeout(
                "list",
                self.client
                    .create_file(&target, &list_directory_open_args()),
            )
            .await
        {
            Ok(resource) => resource,
            Err(error) => {
                listing_open_failure(directory_path, discovered, error)?;
                return Ok(None);
            }
        };
        let directory = match resource {
            Resource::Directory(directory) => Arc::new(directory),
            other => {
                // Closing an unexpected resource is best-effort cleanup.
                let _ = close_resource(other).await;
                listing_not_directory(directory_path, discovered)?;
                return Ok(None);
            }
        };
        let basic: FileBasicInformation = match self
            .backend
            .with_timeout("list", directory.query_info())
            .await
        {
            Ok(basic) => basic,
            Err(error) => {
                let _ = self.backend.with_timeout("close", directory.close()).await;
                return Err(error);
            }
        };
        if let Err(error) = reject_reparse_point("list", basic.file_attributes.reparse_point()) {
            let _ = self.backend.with_timeout("close", directory.close()).await;
            return Err(error);
        }
        let listed = self.enumerate(&directory, budget).await;
        let closed = self.backend.with_timeout("close", directory.close()).await;
        // Close the handle whether or not enumeration reached a limit; the
        // enumeration error takes precedence over a close error.
        let listed = listed?;
        closed?;
        Ok(Some(listed))
    }
}

impl SmbListingSource<'_> {
    async fn enumerate(
        &self,
        directory: &Arc<Directory>,
        budget: &mut ListingBudget,
    ) -> Result<Vec<ListedEntry>, StorageError> {
        let operation_timeout = self.backend.inner.config.operation_timeout;
        let mut entries = self
            .backend
            .with_timeout(
                "list",
                Directory::query::<FileFullDirectoryInformation>(directory, "*"),
            )
            .await?;
        let mut listed = Vec::new();
        loop {
            let entry = tokio::time::timeout(operation_timeout, entries.next())
                .await
                .map_err(|_| {
                    remote_error(
                        StorageProviderErrorKind::Timeout,
                        "list",
                        "operation timed out",
                        true,
                    )
                })?;
            let Some(entry) = entry else {
                break;
            };
            let entry = entry.map_err(|error| map_smb_error("list", error))?;
            let directory = entry.file_attributes.directory();
            let Some(name) = decode_listed_name(entry.file_name.clone()) else {
                // Counted against the limits, but never listed.
                budget.record_entry(&entry.file_name.to_string())?;
                continue;
            };
            if name == "." || name == ".." {
                continue;
            }
            budget.record_entry(&name)?;
            if skip_reparse_listed_entry(entry.file_attributes.reparse_point(), self.sweep) {
                // Never list, enter, or remove anything through a reparse point.
                continue;
            }
            listed.push(ListedEntry {
                name,
                directory,
                last_write: file_time(entry.last_write_time.since_epoch()),
                size: entry.end_of_file,
            });
        }
        Ok(listed)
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

struct WriteCleanupGuard {
    backend: SmbStorageBackend,
    target: String,
    file: Option<File>,
    generation: u64,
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
            armed: true,
        }
    }

    fn file(&self) -> &File {
        self.file
            .as_ref()
            .expect("write cleanup guard must own a file while armed")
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
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                cleanup_write_target(
                    &target,
                    async {
                        let close = backend.with_timeout("close", file.close()).await;
                        if let Err(error) = close
                            && error.is_retryable()
                        {
                            backend.recover_connection(generation).await;
                        }
                    },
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

/// Decides whether a listing may skip a directory it could not open.
///
/// Only the configured root may be absent, which lists as empty. A directory
/// that an enumeration reported must open: skipping it would silently return a
/// truncated listing, which callers such as backup pruning would treat as
/// authoritative. This backend never removes directories.
fn listing_open_failure(
    directory_path: &str,
    discovered: bool,
    error: StorageError,
) -> Result<(), StorageError> {
    if !discovered && is_not_found(&error) {
        return Ok(());
    }
    if discovered && is_not_found(&error) {
        return Err(incomplete_listing(
            directory_path,
            "was not found when opened",
        ));
    }
    Err(error)
}

/// A listed directory that opens as another resource type fails the listing.
fn listing_not_directory(directory_path: &str, discovered: bool) -> Result<(), StorageError> {
    if discovered {
        return Err(incomplete_listing(
            directory_path,
            "did not open as a directory",
        ));
    }
    Ok(())
}

fn incomplete_listing(directory_path: &str, reason: &str) -> StorageError {
    remote_error(
        StorageProviderErrorKind::Protocol,
        "list",
        format!(
            "listing is incomplete: enumerated directory {directory_path:?} {reason}; \
             refusing to return a partial listing"
        ),
        false,
    )
}

/// The SMB client configuration for one backend connection.
///
/// DFS referrals are not followed, so the client connects only to the
/// configured server. Server-to-client notifications are disabled: this
/// backend takes no leases or oplocks it would need them for, and the
/// vendored async notification handler does not drain its channel.
fn client_config(config: &SmbStorageConfig, expected_server_guid: Option<Uuid>) -> ClientConfig {
    let connection = ConnectionConfig {
        expected_server_guid: expected_server_guid.map(guid_from_uuid),
        port: Some(config.port),
        timeout: Some(config.connect_timeout),
        min_dialect: Some(config.min_dialect.protocol()),
        encryption_mode: if config.require_encryption {
            EncryptionMode::Required
        } else {
            EncryptionMode::Allowed
        },
        allow_unsigned_guest_access: false,
        smb2_only_negotiate: true,
        disable_notifications: true,
        ..ConnectionConfig::default()
    };
    ClientConfig {
        connection,
        dfs: false,
        ..ClientConfig::default()
    }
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

/// Converts between the SMB wire GUID and its standard UUID form.
fn guid_from_uuid(uuid: Uuid) -> smb::Guid {
    smb::Guid::from(uuid.to_bytes_le())
}

fn uuid_from_guid(guid: smb::Guid) -> Uuid {
    Uuid::from_bytes_le(<[u8; 16]>::from(guid))
}

async fn close_resource(resource: Resource) -> smb::Result<()> {
    match resource {
        Resource::File(file) => file.close().await,
        Resource::Directory(directory) => directory.close().await,
        Resource::Pipe(pipe) => pipe.close().await,
    }
}

fn validate_server(server: &str) -> Result<(), StorageError> {
    if server.is_empty()
        || server.trim() != server
        || server.contains(['/', '\\', '\0'])
        || server.contains("://")
        || server == "."
        || server == ".."
    {
        return Err(invalid_config(
            "server must be a DNS name or IP address without a scheme or path",
        ));
    }
    Ok(())
}

fn validate_component(name: &str, value: &str) -> Result<(), StorageError> {
    if value.is_empty()
        || value.trim() != value
        || value.contains(['/', '\\', '\0'])
        || value == "."
        || value == ".."
    {
        return Err(invalid_config(&format!("{name} is invalid")));
    }
    Ok(())
}

fn invalid_config(message: &str) -> StorageError {
    remote_error(
        StorageProviderErrorKind::Protocol,
        "configuration",
        message,
        false,
    )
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

/// Seconds from the FILETIME epoch, 1601-01-01, to the Unix epoch.
const FILETIME_UNIX_OFFSET: Duration = Duration::from_secs(11_644_473_600);

/// Converts a FILETIME, as a duration since 1601-01-01 UTC, to a system time.
/// Zero means the server reported no time, and a time before 1970 is not
/// plausible for a file this backend wrote; both are `None`.
fn file_time(since_1601: Duration) -> Option<SystemTime> {
    if since_1601.is_zero() {
        return None;
    }
    since_1601
        .checked_sub(FILETIME_UNIX_OFFSET)
        .and_then(|since_unix| SystemTime::UNIX_EPOCH.checked_add(since_unix))
}

#[cfg(test)]
/// This backend's temporary upload files whose last-write time is at least
/// `older_than` before the server's current time `server_now`. A file
/// without a last-write time, or one after `server_now`, is never stale.
fn stale_temp_files(
    files: Vec<ListedFile>,
    server_now: SystemTime,
    older_than: Duration,
) -> Vec<ListedFile> {
    let mut stale: Vec<ListedFile> = files
        .into_iter()
        .filter(|file| is_stale_temp(&file.key, file.last_write, server_now, older_than))
        .collect();
    stale.sort_by(|a, b| a.key.cmp(&b.key));
    stale
}

/// Whether `key` names one of this backend's temporary files whose
/// last-write time is at least `older_than` before `server_now`.
fn is_stale_temp(
    key: &str,
    last_write: Option<SystemTime>,
    server_now: SystemTime,
    older_than: Duration,
) -> bool {
    is_temp_key(key)
        && last_write
            // A future timestamp is ineligible for stale-file cleanup.
            .and_then(|written| server_now.duration_since(written).ok())
            .is_some_and(|age| age >= older_than)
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

/// Whether `key` names a temporary upload file this backend writes: exactly
/// `.<uuid>.uploading`, or `.<name>.<uuid>.uploading` as versions before 0.9.0
/// wrote, with the UUID in its lowercase hyphenated form. Any other name,
/// including `<name>.<uuid>.uploading` without the leading dot, is a caller's
/// key.
fn is_temp_key(key: &str) -> bool {
    let name = key.rsplit('/').next().unwrap_or(key);
    is_temp_file_name(name) || is_legacy_temp_name(name)
}

/// Whether `name` is `.<name>.<uuid>.uploading`, the temporary name versions
/// before 0.9.0 derived from the target's name.
fn is_legacy_temp_name(name: &str) -> bool {
    name.strip_prefix('.')
        .and_then(|rest| rest.strip_suffix(TEMP_SUFFIX))
        .and_then(|stem| stem.rsplit_once('.'))
        .is_some_and(|(target, uuid)| !target.is_empty() && is_canonical_uuid(uuid))
}

/// Validates a listing prefix: the shared rules, and no `:` (see
/// [`check_key_within`]).
fn check_listing_prefix(prefix: &str) -> Result<(), StorageError> {
    crate::blob::validate_blob_prefix(prefix)?;
    if prefix.contains(':') {
        return Err(StorageError::InvalidStorageKey {
            key: prefix.to_string(),
        });
    }
    Ok(())
}

/// `STATUS_DELETE_PENDING`: the file has a pending delete and closes for good
/// once its last handle closes.
const STATUS_DELETE_PENDING: u32 = 0xC000_0056;

/// Fails a connection whose server selected a dialect below `minimum`.
fn check_negotiated_dialect(
    minimum: SmbDialect,
    negotiated: SmbDialect,
) -> Result<(), StorageError> {
    if negotiated < minimum {
        return Err(remote_error(
            StorageProviderErrorKind::SecurityNegotiation,
            "connect",
            format!(
                "server negotiated {negotiated:?}, below the configured minimum dialect {minimum:?}"
            ),
            false,
        ));
    }
    Ok(())
}

/// A listed name, or `None` when it is not valid UTF-16. Such a name cannot
/// be a key, and decoding it lossily could merge distinct names into one key
/// that opens neither file.
fn decode_listed_name(name: SizedWideString) -> Option<String> {
    String::try_from(name).ok()
}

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

mod write;
#[cfg(test)]
use write::SmbBlockWriter;
use write::{TimedSmbBlockWriter, write_request_payload_limit, write_stream_to_writer};
