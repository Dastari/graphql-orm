use super::*;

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
    pub(super) fn protocol(self) -> Dialect {
        match self {
            Self::Smb2_0_2 => Dialect::Smb0202,
            Self::Smb2_1 => Dialect::Smb021,
            Self::Smb3_0 => Dialect::Smb030,
            Self::Smb3_0_2 => Dialect::Smb0302,
            Self::Smb3_1_1 => Dialect::Smb0311,
        }
    }

    pub(super) fn from_protocol(value: Dialect) -> Self {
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

    pub(super) fn authenticated_username(&self) -> String {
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
pub(super) struct SmbDiagnosticCounters {
    pub(super) active_uploads: AtomicU64,
    pub(super) uploads_started: AtomicU64,
    pub(super) uploads_completed: AtomicU64,
    pub(super) uploads_failed: AtomicU64,
    pub(super) bytes_uploaded: AtomicU64,
    pub(super) write_requests: AtomicU64,
    pub(super) partial_write_responses: AtomicU64,
    pub(super) bytes_downloaded: AtomicU64,
    pub(super) read_requests: AtomicU64,
    pub(super) reconnects: AtomicU64,
    pub(super) directory_cache_hits: AtomicU64,
    pub(super) directory_cache_misses: AtomicU64,
    pub(super) directory_create_requests: AtomicU64,
    pub(super) directory_coalesced_waits: AtomicU64,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct SmbConnectionProperties {
    pub(super) server_guid: Uuid,
    pub(super) negotiated_dialect: SmbDialect,
    pub(super) signing_active: bool,
    pub(super) encryption_active: bool,
    pub(super) max_read_size: u32,
    pub(super) max_write_size: u32,
    pub(super) max_transact_size: u32,
    pub(super) write_request_payload_limit: usize,
}

/// The SMB client configuration for one backend connection.
///
/// DFS referrals are not followed, so the client connects only to the
/// configured server. Server-to-client notifications are disabled: this
/// backend takes no leases or oplocks it would need them for, and the
/// vendored async notification handler does not drain its channel.
pub(super) fn client_config(
    config: &SmbStorageConfig,
    expected_server_guid: Option<Uuid>,
) -> ClientConfig {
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

/// Converts between the SMB wire GUID and its standard UUID form.
pub(super) fn guid_from_uuid(uuid: Uuid) -> smb::Guid {
    smb::Guid::from(uuid.to_bytes_le())
}

pub(super) fn uuid_from_guid(guid: smb::Guid) -> Uuid {
    Uuid::from_bytes_le(<[u8; 16]>::from(guid))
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

pub(super) fn invalid_config(message: &str) -> StorageError {
    remote_error(
        StorageProviderErrorKind::Protocol,
        "configuration",
        message,
        false,
    )
}

/// Fails a connection whose server selected a dialect below `minimum`.
pub(super) fn check_negotiated_dialect(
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
