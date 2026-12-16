use std::{fmt, sync::Arc, time::Duration};

use async_trait::async_trait;
use aws_credential_types::Credentials;
use aws_sdk_s3::{
    Client,
    config::{
        Builder as S3ConfigBuilder, Region, http::HttpResponse, retry::RetryConfig,
        timeout::TimeoutConfig,
    },
    error::{DisplayErrorContext, ProvideErrorMetadata, SdkError},
    primitives::ByteStream,
    types::{CompletedMultipartUpload, CompletedPart},
};
use bytes::{Buf, Bytes, BytesMut};
use futures_util::{
    StreamExt,
    future::{Either, select},
    stream::{self, FuturesOrdered},
};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use time::OffsetDateTime;
use tokio::sync::OnceCell;

use crate::{
    BlobBody, BlobListPage, BlobMetadata, BlobPutOptions, BlobStore, BlobWriteOutcome,
    ObjectStorage, StorageBackend, StorageByteStream, StorageError, StorageObjectBody,
    StoredObject, collect_storage_stream, validate_blob_key,
};

const MULTIPART_PART_SIZE: usize = 8 * 1024 * 1024;
const MULTIPART_IN_FLIGHT: usize = 4;
const DEFAULT_MULTIPART_BUFFER_BUDGET: usize = 32 * 1024 * 1024;
const MAX_STREAMING_PART_SIZE: usize = 64 * 1024 * 1024;
const LATE_PART_THRESHOLD: i32 = 8_192;
const MAX_PART_NUMBER: i32 = crate::MULTIPART_MAX_PART_NUMBER as i32;
const DEFAULT_S3_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_S3_READ_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_S3_OPERATION_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(300);

/// Most characters of a server's error message, or of a transport failure,
/// that a provider error keeps.
const MAX_S3_ERROR_TEXT_CHARS: usize = 256;

/// Configuration for an S3-compatible storage backend.
///
/// Implements Serde deserialization from a string-valued `secret_access_key`
/// field. Serde serialization is unavailable. Zeroization covers the stored
/// secret. Callers manage plaintext configuration text, environment strings,
/// and intermediate `String` buffers.
///
/// ```compile_fail,E0277
/// use graphql_orm_storage::S3StorageConfig;
///
/// fn requires_serialization<T: serde::Serialize>() {}
/// requires_serialization::<S3StorageConfig>();
/// ```
#[derive(Clone, Deserialize)]
pub struct S3StorageConfig {
    /// S3-compatible endpoint URL.
    pub endpoint_url: String,
    /// Provider region.
    pub region: String,
    /// Bucket name.
    pub bucket: String,
    /// Optional key prefix prepended by the provider implementation.
    pub key_prefix: Option<String>,
    /// Access key identifier.
    pub access_key_id: String,
    /// Secret access key. Redacted from debug output and zeroized on drop.
    pub secret_access_key: SecretString,
    /// Whether to use path-style addressing.
    pub path_style: bool,
}

impl PartialEq for S3StorageConfig {
    fn eq(&self, other: &Self) -> bool {
        self.endpoint_url == other.endpoint_url
            && self.region == other.region
            && self.bucket == other.bucket
            && self.key_prefix == other.key_prefix
            && self.access_key_id == other.access_key_id
            && self.path_style == other.path_style
            && bool::from(
                self.secret_access_key
                    .expose_secret()
                    .as_bytes()
                    .ct_eq(other.secret_access_key.expose_secret().as_bytes()),
            )
    }
}

impl Eq for S3StorageConfig {}

impl fmt::Debug for S3StorageConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("S3StorageConfig")
            .field("endpoint_url", &self.endpoint_url)
            .field("region", &self.region)
            .field("bucket", &self.bucket)
            .field("key_prefix", &self.key_prefix)
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"<redacted>")
            .field("path_style", &self.path_style)
            .finish()
    }
}

/// Capacity admission mode for an [`S3StorageBackend`].
///
/// S3-compatible APIs expose no universal caller-available byte-capacity query,
/// so [`S3StorageBackend`] defaults to [`Self::Unsupported`]. Hosts that have
/// verified their S3 provider manages capacity without a physical byte-capacity
/// API may opt into [`Self::ProviderManaged`] via
/// [`S3StorageBackend::with_capacity_mode`]; even then,
/// [`StorageCapacitySemantics::ProviderManaged`](crate::StorageCapacitySemantics::ProviderManaged)
/// reports no available byte count and is never an unlimited reservation grant.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum S3CapacityMode {
    /// Fail closed as [`StorageCapacitySemantics::Unsupported`](crate::StorageCapacitySemantics::Unsupported)
    /// (default).
    #[default]
    Unsupported,
    /// Report [`StorageCapacitySemantics::ProviderManaged`](crate::StorageCapacitySemantics::ProviderManaged)
    /// with no physical byte-capacity estimate. Consuming services must still
    /// enforce a finite service-owned quota.
    ProviderManaged,
}

impl S3CapacityMode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::ProviderManaged => "provider_managed",
        }
    }
}

/// S3-compatible storage backend.
#[derive(Clone, Debug)]
pub struct S3StorageBackend {
    pub(crate) config: S3StorageConfig,
    pub(crate) client: Client,
    pub(crate) multipart_max_part_size: u64,
    multipart_buffer_budget: usize,
    allow_insecure_http: bool,
    capacity_mode: S3CapacityMode,
    connect_timeout: Duration,
    read_timeout: Duration,
    operation_attempt_timeout: Duration,
    /// Whether this instance may send conditional creates. Shared only by
    /// clones, which have the same immutable configuration.
    conditional_create: Arc<ConditionalCreateCapability>,
}

/// The conditional-create capability of one backend instance.
#[derive(Debug, Default)]
struct ConditionalCreateCapability {
    /// The host asserted that the provider enforces `If-None-Match: *`.
    verified_by_host: bool,
    /// Set once a probe passed. A failed probe is never cached.
    probed: OnceCell<()>,
}

impl S3StorageBackend {
    /// Creates a new S3-compatible backend.
    ///
    /// Plaintext `http://` endpoints are refused unless the host explicitly
    /// calls [`Self::with_allow_insecure_http`]. Default connect, socket-read,
    /// and per-attempt timeouts are configured automatically and may be
    /// overridden with [`Self::with_connect_timeout`],
    /// [`Self::with_read_timeout`], and
    /// [`Self::with_operation_attempt_timeout`].
    #[must_use]
    pub fn new(config: S3StorageConfig) -> Self {
        let connect_timeout = DEFAULT_S3_CONNECT_TIMEOUT;
        let read_timeout = DEFAULT_S3_READ_TIMEOUT;
        let operation_attempt_timeout = DEFAULT_S3_OPERATION_ATTEMPT_TIMEOUT;
        let client = build_s3_client(
            &config,
            connect_timeout,
            read_timeout,
            operation_attempt_timeout,
        );

        Self {
            config,
            client,
            multipart_max_part_size: crate::s3_multipart::DEFAULT_MAX_PART_SIZE,
            multipart_buffer_budget: DEFAULT_MULTIPART_BUFFER_BUDGET,
            allow_insecure_http: false,
            capacity_mode: S3CapacityMode::Unsupported,
            connect_timeout,
            read_timeout,
            operation_attempt_timeout,
            conditional_create: Arc::default(),
        }
    }

    /// Explicitly permits or refuses plaintext `http://` endpoints.
    ///
    /// Plaintext HTTP is refused by default so credentials and object bytes are
    /// not sent without TLS unless the host opts in explicitly (for example,
    /// for a local test endpoint).
    #[must_use]
    pub fn with_allow_insecure_http(mut self, allow: bool) -> Self {
        self.allow_insecure_http = allow;
        self
    }

    /// Configures how [`BlobStore::observe_capacity`] classifies this S3
    /// backend (default [`S3CapacityMode::Unsupported`]).
    ///
    /// S3 exposes no universal caller-available quota API, so this backend
    /// never fabricates byte counts or falls back to local disk. Opt into
    /// [`S3CapacityMode::ProviderManaged`] only when the host has verified
    /// provider-managed capacity semantics and enforces a finite service-owned
    /// quota separately.
    #[must_use]
    pub fn with_capacity_mode(mut self, mode: S3CapacityMode) -> Self {
        self.capacity_mode = mode;
        self
    }

    /// Sets the byte budget per automatic multipart upload (default 32 MiB).
    ///
    /// The budget covers queued part bodies and the part being assembled.
    /// Up to four requests may run concurrently. A part larger than the
    /// budget runs alone, so adaptive part sizes can still reach 64 MiB.
    /// Caller stream frames and HTTP client overhead are outside this budget.
    #[must_use]
    pub fn with_multipart_buffer_budget(mut self, bytes: usize) -> Self {
        self.multipart_buffer_budget = bytes;
        self
    }

    /// Overrides the TCP/TLS connection timeout (default 10 seconds).
    #[must_use]
    pub fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self.client = build_s3_client(
            &self.config,
            self.connect_timeout,
            self.read_timeout,
            self.operation_attempt_timeout,
        );
        self
    }

    /// Overrides the per-read socket idle timeout (default 60 seconds).
    #[must_use]
    pub fn with_read_timeout(mut self, timeout: Duration) -> Self {
        self.read_timeout = timeout;
        self.client = build_s3_client(
            &self.config,
            self.connect_timeout,
            self.read_timeout,
            self.operation_attempt_timeout,
        );
        self
    }

    /// Overrides the per-attempt operation timeout (default 300 seconds).
    #[must_use]
    pub fn with_operation_attempt_timeout(mut self, timeout: Duration) -> Self {
        self.operation_attempt_timeout = timeout;
        self.client = build_s3_client(
            &self.config,
            self.connect_timeout,
            self.read_timeout,
            self.operation_attempt_timeout,
        );
        self
    }

    /// Refuses plaintext `http://` endpoints before sending any request unless
    /// the host opted in via [`Self::with_allow_insecure_http`].
    pub(crate) fn check_transport_policy(
        &self,
        operation: &'static str,
    ) -> Result<(), StorageError> {
        let endpoint = self.config.endpoint_url.trim();
        let is_plaintext_http = endpoint
            .get(..7)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("http://"));
        if is_plaintext_http && !self.allow_insecure_http {
            return Err(StorageError::RemoteProvider {
                backend: StorageBackend::S3.as_str().to_string(),
                kind: crate::StorageProviderErrorKind::SecurityNegotiation,
                operation: operation.to_string(),
                message: "S3 endpoint uses plaintext http://; use https:// or call S3StorageBackend::with_allow_insecure_http(true)".to_string(),
                retryable: false,
            });
        }
        Ok(())
    }

    /// Asserts, as the host's responsibility, that the provider enforces
    /// `If-None-Match: *` on `PutObject` and `CompleteMultipartUpload`, so
    /// conditional creates skip [`Self::probe_conditional_create`].
    ///
    /// Use it only where the probe's writes are not permitted and the
    /// provider's enforcement was verified another way. If the assertion is
    /// wrong, `put_blob_if_not_exists` can report success to two writers of
    /// the same key, so two holders can acquire one repository lock and
    /// concurrent writers can replace each other's objects.
    #[must_use]
    pub fn with_conditional_writes_verified_by_host(mut self) -> Self {
        self.conditional_create = Arc::new(ConditionalCreateCapability {
            verified_by_host: true,
            probed: OnceCell::new(),
        });
        self
    }

    /// Fails closed unless this instance's provider is known to enforce
    /// conditional creates: the host asserted it, or a probe on this instance
    /// passed. Runs the probe on first use; only a pass is cached.
    pub(crate) async fn require_conditional_create(&self) -> Result<(), StorageError> {
        if self.conditional_create.verified_by_host {
            return Ok(());
        }
        self.conditional_create
            .probed
            .get_or_try_init(|| async {
                self.probe_conditional_create()
                    .await
                    .map_err(conditional_create_unverified)
            })
            .await
            .map(|_| ())
    }

    /// Sets the largest accepted multipart part, between 5 MiB and 5 GiB.
    ///
    /// Each in-flight [`upload_part`](crate::MultipartBlobStore::upload_part)
    /// holds up to this many bytes in memory, because S3 requires the part
    /// length before the body. The default is 64 MiB.
    #[must_use]
    pub fn with_multipart_max_part_size(mut self, bytes: u64) -> Self {
        self.multipart_max_part_size = bytes.clamp(
            crate::s3_multipart::MIN_PART_SIZE,
            crate::s3_multipart::MAX_PART_SIZE,
        );
        self
    }

    /// Returns the backend configuration.
    #[must_use]
    pub const fn config(&self) -> &S3StorageConfig {
        &self.config
    }

    fn capacity_binding(&self) -> Result<crate::StorageCapacityBinding, StorageError> {
        let normalized_prefix = match self.config.key_prefix.as_deref() {
            Some(prefix) => {
                let trimmed = prefix.trim_matches('/');
                if trimmed.is_empty() {
                    None
                } else {
                    validate_blob_key(trimmed)?;
                    Some(trimmed)
                }
            }
            None => None,
        };
        let endpoint = validate_and_normalize_s3_endpoint_url(&self.config.endpoint_url)?;
        let bucket = self.config.bucket.trim();
        let destination = match normalized_prefix {
            Some(prefix) => format!("s3:{endpoint}#{bucket}/{prefix}"),
            None => format!("s3:{endpoint}#{bucket}"),
        };
        let account_identity = format!("s3:access_key_id={}", self.config.access_key_id.trim());
        let placement_identity = Some(format!(
            "s3-region:{}:path_style={}",
            self.config.region.trim(),
            self.config.path_style
        ));
        let allow_insecure_http = if self.allow_insecure_http {
            "true"
        } else {
            "false"
        };
        Ok(crate::StorageCapacityBinding::new(
            StorageBackend::S3,
            destination,
            account_identity,
            placement_identity,
            &[
                ("capacity_mode", self.capacity_mode.as_str()),
                ("allow_insecure_http", allow_insecure_http),
            ],
        ))
    }

    /// Checks that the provider enforces `If-None-Match: *`, which
    /// [`BlobStore::put_blob_if_not_exists`], and so repository locks and
    /// content deduplication, rely on.
    ///
    /// Some S3-compatible providers accept the header but ignore it; on them
    /// a conditional create silently replaces an existing object and a lock
    /// is not exclusive. Every instance runs this probe before its first
    /// conditional create, unless the host called
    /// [`Self::with_conditional_writes_verified_by_host`], and fails the
    /// create when it does not pass; hosts may also call it directly at
    /// startup.
    ///
    /// The probe creates a random object, `.graphql-orm-probe-<uuid>` below
    /// the key prefix, and then tries to create the same key again with a
    /// conditional `PutObject` and with a conditional one-part multipart
    /// completion. Both must be refused, and the object must keep its first
    /// content. The probe then deletes its object, also after a failure. It
    /// needs permission to write, read and delete below the key prefix.
    ///
    /// Its limits: it sends only a tiny `PutObject` and a one-part
    /// completion, so it cannot certify enforcement that depends on object
    /// size, part count, or a proxy or gateway that treats other requests
    /// differently. If it is cancelled, or its cleanup fails, its
    /// `.graphql-orm-probe-<uuid>` object, and possibly an incomplete
    /// multipart upload for that key, can remain below the key prefix; both
    /// are safe to delete.
    ///
    /// # Errors
    ///
    /// Returns non-retryable [`StorageError::UnsupportedOperation`] when the
    /// provider ignores the condition, and the request's error when a request
    /// fails.
    pub async fn probe_conditional_create(&self) -> Result<(), StorageError> {
        let key = format!(".graphql-orm-probe-{}", uuid::Uuid::new_v4());
        let provider_key = self.provider_key(&key)?;
        self.check_transport_policy("conditional_create_probe")?;
        let probed = self.probe_conditional_create_at(&provider_key).await;
        // The key is unique and random, so an ordinary, retried delete is safe.
        let deleted = self.delete_blob(&key).await;
        probed?;
        deleted
    }

    async fn probe_conditional_create_at(&self, provider_key: &str) -> Result<(), StorageError> {
        let ignored = |request: &str| StorageError::UnsupportedOperation {
            operation: format!(
                "S3 conditional create: the provider ignored If-None-Match: * on {request}, \
                 so put_blob_if_not_exists and repository locks would not be exclusive"
            ),
        };
        let first = Bytes::from(uuid::Uuid::new_v4().simple().to_string());
        let second = Bytes::from(uuid::Uuid::new_v4().simple().to_string());
        let options = BlobPutOptions::default();
        if !self
            .put_single_blob(provider_key, first.clone(), options.clone(), true)
            .await?
        {
            return Err(StorageError::Provider {
                backend: StorageBackend::S3.as_str().to_string(),
                message: "the random conditional-create probe key already existed".to_string(),
                retryable: false,
            });
        }
        if self
            .put_single_blob(provider_key, second.clone(), options.clone(), true)
            .await?
        {
            return Err(ignored("PutObject"));
        }

        let mut state = self.create_multipart_upload(provider_key, &options).await?;
        let guard = MultipartAbortGuard::new(self, provider_key, &state);
        match self
            .upload_part(provider_key, &state.upload_id, 1, second)
            .await
        {
            Ok(part) => state.completed_parts.push(part),
            Err(error) => {
                guard.abort().await;
                return Err(error);
            }
        }
        // Completion aborts the upload itself unless it creates the object.
        let completed = self
            .complete_multipart_upload(provider_key, state, true)
            .await;
        guard.disarm();
        if completed? {
            return Err(ignored("CompleteMultipartUpload"));
        }

        // A refusal must also have left the first content in place.
        let output = self
            .client
            .get_object()
            .bucket(&self.config.bucket)
            .key(provider_key)
            .send()
            .await
            .map_err(map_s3_error)?;
        let mut body = output.body;
        let mut stored = BytesMut::new();
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(|error| StorageError::Provider {
                backend: StorageBackend::S3.as_str().to_string(),
                message: format!(
                    "S3 response could not be read: {}",
                    bounded_text(&DisplayErrorContext(&error).to_string())
                ),
                retryable: true,
            })?;
            stored.extend_from_slice(&chunk);
            if stored.len() > first.len() {
                break;
            }
        }
        if stored != first {
            return Err(ignored("a refused request that still replaced the object"));
        }
        Ok(())
    }

    pub(crate) fn provider_key(&self, key: &str) -> Result<String, StorageError> {
        validate_blob_key(key)?;
        let Some(prefix) = self.config.key_prefix.as_deref() else {
            return Ok(key.to_string());
        };
        let prefix = prefix.trim_matches('/');
        if prefix.is_empty() {
            return Ok(key.to_string());
        }
        validate_blob_key(prefix)?;
        Ok(format!("{prefix}/{key}"))
    }

    /// The backend key for a provider key, or none when the provider key lies
    /// outside this backend's `key_prefix`, for example another prefix sharing
    /// the bucket.
    pub(crate) fn strip_provider_prefix(&self, provider_key: &str) -> Option<String> {
        let prefix = self
            .config
            .key_prefix
            .as_deref()
            .map(|prefix| prefix.trim_matches('/'))
            .unwrap_or_default();
        if prefix.is_empty() {
            return Some(provider_key.to_string());
        }
        provider_key
            .strip_prefix(prefix)
            .and_then(|key| key.strip_prefix('/'))
            .map(ToString::to_string)
    }

    /// The provider prefix for listing backend keys that start with `prefix`.
    /// An empty prefix lists exactly this backend's `key_prefix/` namespace, so
    /// `proj` never matches `project2/...`. A trailing `/` is kept.
    pub(crate) fn listing_prefix(&self, prefix: &str) -> Result<String, StorageError> {
        crate::blob::validate_blob_prefix(prefix)?;
        if !prefix.is_empty() {
            return Ok(match prefix.strip_suffix('/') {
                Some(directory) => format!("{}/", self.provider_key(directory)?),
                None => self.provider_key(prefix)?,
            });
        }
        let key_prefix = self
            .config
            .key_prefix
            .as_deref()
            .map(|prefix| prefix.trim_matches('/'))
            .unwrap_or_default();
        if key_prefix.is_empty() {
            return Ok(String::new());
        }
        // Keyed operations validate the prefix through `provider_key`.
        validate_blob_key(key_prefix)?;
        Ok(format!("{key_prefix}/"))
    }

    async fn put_blob_inner(
        &self,
        key: &str,
        body: StorageByteStream,
        options: BlobPutOptions,
        if_not_exists: bool,
    ) -> Result<Option<BlobWriteOutcome>, StorageError> {
        let provider_key = self.provider_key(key)?;
        self.check_transport_policy("put")?;
        let hint = body.size_hint();
        let mut reader = UploadPartReader {
            stream: body.into_inner().fuse(),
            pending: Bytes::new(),
            hasher: Sha256::new(),
            size_bytes: 0,
        };
        let first = reader.next_part(MULTIPART_PART_SIZE).await?;
        if first.len() < MULTIPART_PART_SIZE {
            let written = self
                .put_single_blob(&provider_key, first, options, if_not_exists)
                .await?;
            return Ok(written.then(|| reader.outcome()));
        }

        let mut state = self
            .create_multipart_upload(&provider_key, &options)
            .await?;
        let guard = MultipartAbortGuard::new(self, &provider_key, &state);
        // Keep at most four requests in flight and retain their receipts in
        // part order even if the server completes requests out of order.
        let streamed: Result<(), StorageError> = async {
            let upload_part = |number, bytes: Bytes| {
                let size = bytes.len();
                let upload = self.upload_part(&provider_key, &state.upload_id, number, bytes);
                async move { Ok::<_, StorageError>((size, upload.await?)) }
            };
            let mut pending = FuturesOrdered::new();
            pending.push_back(upload_part(1, first));
            let mut pending_bytes = MULTIPART_PART_SIZE;
            let mut number = 2;
            loop {
                let part_size = streaming_part_size(number, hint);
                // Reserve space before reading. A part larger than the budget
                // must run alone to keep the full adaptive range of part sizes.
                let remaining_budget = self.multipart_buffer_budget.saturating_sub(part_size);
                while pending.len() == MULTIPART_IN_FLIGHT || pending_bytes > remaining_budget {
                    let (size, part) = pending.next().await.expect("queued part")?;
                    pending_bytes -= size;
                    state.completed_parts.push(part);
                }

                // Keep polling earlier requests even if the body stalls.
                // A completed upload must not cancel the reader mid-part.
                let mut reading = std::pin::pin!(reader.next_part(part_size));
                let bytes = loop {
                    if pending.is_empty() {
                        break reading.await?;
                    }
                    match select(reading.as_mut(), pending.next()).await {
                        Either::Left((bytes, _)) => break bytes?,
                        Either::Right((part, _)) => {
                            let (size, part) = part.expect("a nonempty queue has a part")?;
                            pending_bytes -= size;
                            state.completed_parts.push(part);
                        }
                    }
                };
                if bytes.is_empty() {
                    break;
                }
                if number > MAX_PART_NUMBER {
                    return Err(crate::multipart::multipart_error(
                        key,
                        crate::MultipartErrorKind::PartNumberOutOfRange,
                    ));
                }
                pending_bytes += bytes.len();
                pending.push_back(upload_part(number, bytes));
                number += 1;
            }
            while let Some(part) = pending.next().await {
                state.completed_parts.push(part?.1);
            }
            Ok(())
        }
        .await;
        if let Err(error) = streamed {
            guard.abort().await;
            return Err(error);
        }
        // Completion aborts the upload itself when it fails.
        let completed = self
            .complete_multipart_upload(&provider_key, state, if_not_exists)
            .await;
        guard.disarm();
        Ok(completed?.then(|| reader.outcome()))
    }

    async fn put_single_blob(
        &self,
        provider_key: &str,
        bytes: Bytes,
        options: BlobPutOptions,
        if_not_exists: bool,
    ) -> Result<bool, StorageError> {
        let mut request = self
            .client
            .put_object()
            .bucket(&self.config.bucket)
            .key(provider_key)
            .body(ByteStream::from(bytes));

        if let Some(content_type) = options.content_type {
            request = request.content_type(content_type);
        }
        if !if_not_exists {
            return request.send().await.map(|_| true).map_err(map_s3_error);
        }
        // One attempt: a retry after a lost success would fail the condition
        // against this writer's own object and report the key as taken.
        match request
            .if_none_match("*")
            .customize()
            .config_override(single_attempt_config())
            .send()
            .await
        {
            Ok(_) => Ok(true),
            Err(err) if is_precondition_failed(&err) => Ok(false),
            Err(err) => Err(conditional_create_error(err)),
        }
    }

    async fn create_multipart_upload(
        &self,
        provider_key: &str,
        options: &BlobPutOptions,
    ) -> Result<MultipartUploadState, StorageError> {
        let mut request = self
            .client
            .create_multipart_upload()
            .bucket(&self.config.bucket)
            .key(provider_key);

        if let Some(content_type) = options.content_type.as_deref() {
            request = request.content_type(content_type);
        }

        let output = request.send().await.map_err(map_s3_error)?;
        let upload_id = output.upload_id().ok_or_else(|| StorageError::Provider {
            backend: StorageBackend::S3.as_str().to_string(),
            message: "S3 multipart upload did not return an upload id".to_string(),
            retryable: true,
        })?;

        Ok(MultipartUploadState {
            upload_id: upload_id.to_string(),
            completed_parts: Vec::new(),
        })
    }

    async fn upload_part(
        &self,
        provider_key: &str,
        upload_id: &str,
        part_number: i32,
        bytes: Bytes,
    ) -> Result<CompletedPart, StorageError> {
        let output = self
            .client
            .upload_part()
            .bucket(&self.config.bucket)
            .key(provider_key)
            .upload_id(upload_id)
            .part_number(part_number)
            .body(ByteStream::from(bytes))
            .send()
            .await
            .map_err(map_s3_error)?;

        Ok(CompletedPart::builder()
            .set_e_tag(output.e_tag().map(ToString::to_string))
            .part_number(part_number)
            .build())
    }

    /// Completes the upload, returning `false` when `if_not_exists` is set
    /// and the key already exists. Any failure aborts the upload.
    async fn complete_multipart_upload(
        &self,
        provider_key: &str,
        state: MultipartUploadState,
        if_not_exists: bool,
    ) -> Result<bool, StorageError> {
        let upload_id = state.upload_id.clone();
        let completed = CompletedMultipartUpload::builder()
            .set_parts(Some(state.completed_parts))
            .build();
        let request = self
            .client
            .complete_multipart_upload()
            .bucket(&self.config.bucket)
            .key(provider_key)
            .upload_id(&upload_id)
            .multipart_upload(completed);

        let completed = if if_not_exists {
            // The completion commits a conditional create: one attempt, as
            // for a single conditional put. An abort after an unknown outcome
            // cannot remove an object the completion already made.
            match request
                .if_none_match("*")
                .customize()
                .config_override(single_attempt_config())
                .send()
                .await
            {
                Ok(_) => return Ok(true),
                Err(err) if is_precondition_failed(&err) => Ok(false),
                Err(err) => Err(conditional_create_error(err)),
            }
        } else {
            match request.send().await {
                Ok(_) => return Ok(true),
                Err(err) => Err(map_s3_error(err)),
            }
        };
        // Best-effort abort preserves the conditional publication failure.
        let _ = self
            .client
            .abort_multipart_upload()
            .bucket(&self.config.bucket)
            .key(provider_key)
            .upload_id(upload_id)
            .send()
            .await;
        completed
    }
}

/// Aborts a started multipart upload unless disarmed. Dropping an armed
/// guard, as when the write is cancelled, spawns a best-effort abort on the
/// current Tokio runtime.
struct MultipartAbortGuard {
    client: Client,
    bucket: String,
    key: String,
    upload_id: Option<String>,
}

impl MultipartAbortGuard {
    fn new(backend: &S3StorageBackend, provider_key: &str, state: &MultipartUploadState) -> Self {
        Self {
            client: backend.client.clone(),
            bucket: backend.config.bucket.clone(),
            key: provider_key.to_string(),
            upload_id: Some(state.upload_id.clone()),
        }
    }

    fn request(&self, upload_id: String) -> impl std::future::Future<Output = ()> + use<> {
        let request = self
            .client
            .abort_multipart_upload()
            .bucket(&self.bucket)
            .key(&self.key)
            .upload_id(upload_id);
        async move {
            // The bucket lifecycle can reclaim an upload that this abort leaves behind.
            let _ = request.send().await;
        }
    }

    /// Aborts the upload, ignoring a failure: an upload left behind is
    /// removed by the bucket's lifecycle rules, if any. The guard stays armed
    /// until the request finishes, so cancelling this abort spawns another.
    async fn abort(mut self) {
        if let Some(upload_id) = self.upload_id.clone() {
            self.request(upload_id).await;
            self.upload_id = None;
        }
    }

    fn disarm(mut self) {
        self.upload_id = None;
    }
}

impl Drop for MultipartAbortGuard {
    fn drop(&mut self) {
        if let Some(upload_id) = self.upload_id.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(self.request(upload_id));
        }
    }
}

#[async_trait]
impl BlobStore for S3StorageBackend {
    async fn delete_blob_once(&self, key: &str) -> Result<(), StorageError> {
        let provider_key = self.provider_key(key)?;
        self.check_transport_policy("delete_once")?;
        self.client
            .delete_object()
            .bucket(&self.config.bucket)
            .key(provider_key)
            .customize()
            .config_override(single_attempt_config())
            .send()
            .await
            .map_err(|error| StorageError::single_attempt(map_s3_error(error)))?;
        Ok(())
    }

    fn backend(&self) -> StorageBackend {
        StorageBackend::S3
    }

    fn as_multipart(&self) -> Option<&dyn crate::MultipartBlobStore> {
        Some(self)
    }

    async fn observe_capacity(&self) -> Result<crate::StorageCapacityObservation, StorageError> {
        self.check_transport_policy("observe_capacity")?;
        let binding = self.capacity_binding()?;
        let observed_at = OffsetDateTime::now_utc();
        let expires_at = Some(crate::capacity::default_expires_at(observed_at));
        match self.capacity_mode {
            S3CapacityMode::Unsupported => Ok(crate::StorageCapacityObservation::unsupported(
                binding,
                observed_at,
            )
            .with_expires_at(expires_at)),
            S3CapacityMode::ProviderManaged => {
                Ok(crate::StorageCapacityObservation::provider_managed(
                    binding,
                    observed_at,
                    expires_at,
                ))
            }
        }
    }

    async fn put_blob(
        &self,
        key: &str,
        body: StorageByteStream,
        options: BlobPutOptions,
    ) -> Result<BlobWriteOutcome, StorageError> {
        self.put_blob_inner(key, body, options, false)
            .await?
            .ok_or_else(|| StorageError::PreconditionFailed {
                key: key.to_string(),
                condition: "blob unexpectedly already exists".to_string(),
            })
    }

    async fn put_blob_if_not_exists(
        &self,
        key: &str,
        body: StorageByteStream,
        options: BlobPutOptions,
    ) -> Result<Option<BlobWriteOutcome>, StorageError> {
        self.provider_key(key)?;
        self.check_transport_policy("put_if_not_exists")?;
        self.require_conditional_create().await?;
        self.put_blob_inner(key, body, options, true).await
    }

    async fn get_blob(&self, key: &str) -> Result<BlobBody, StorageError> {
        let provider_key = self.provider_key(key)?;
        self.check_transport_policy("get")?;
        let output = match self
            .client
            .get_object()
            .bucket(&self.config.bucket)
            .key(&provider_key)
            .send()
            .await
        {
            Ok(output) => output,
            Err(err) if is_missing_error(&err) => {
                return Err(StorageError::MissingBlob {
                    key: key.to_string(),
                });
            }
            Err(err) => return Err(map_s3_error(err)),
        };

        let metadata = BlobMetadata {
            key: key.to_string(),
            size_bytes: output
                .content_length()
                // A negative provider length is reported as unknown.
                .and_then(|size| u64::try_from(size).ok()),
            sha256_hex: None,
            etag: output.e_tag().map(ToString::to_string),
            last_modified: s3_time(output.last_modified()),
        };
        let body = s3_body(output.body, metadata.size_bytes, "S3 object stream failed");
        Ok(BlobBody {
            key: key.to_string(),
            metadata: Some(metadata),
            body,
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
        if range.start == range.end {
            let metadata = self
                .head_blob(key)
                .await?
                .ok_or_else(|| StorageError::MissingBlob {
                    key: key.to_string(),
                })?;
            return Ok(BlobBody {
                key: key.to_string(),
                metadata: Some(metadata),
                body: StorageByteStream::from_bytes(Bytes::new()),
            });
        }

        let provider_key = self.provider_key(key)?;
        self.check_transport_policy("get_range")?;
        let range_header = format!("bytes={}-{}", range.start, range.end - 1);
        let output = match self
            .client
            .get_object()
            .bucket(&self.config.bucket)
            .key(&provider_key)
            .range(range_header)
            .send()
            .await
        {
            Ok(output) => output,
            Err(err) if is_missing_error(&err) => {
                return Err(StorageError::MissingBlob {
                    key: key.to_string(),
                });
            }
            Err(err) => return Err(map_s3_error(err)),
        };

        let metadata = BlobMetadata {
            key: key.to_string(),
            size_bytes: output
                .content_length()
                // A negative provider length is reported as unknown.
                .and_then(|size| u64::try_from(size).ok()),
            sha256_hex: None,
            etag: output.e_tag().map(ToString::to_string),
            last_modified: s3_time(output.last_modified()),
        };
        let body = s3_body(
            output.body,
            metadata.size_bytes,
            "S3 object range stream failed",
        );
        Ok(BlobBody {
            key: key.to_string(),
            metadata: Some(metadata),
            body,
        })
    }

    async fn blob_exists(&self, key: &str) -> Result<bool, StorageError> {
        Ok(self.head_blob(key).await?.is_some())
    }

    async fn head_blob(&self, key: &str) -> Result<Option<BlobMetadata>, StorageError> {
        let provider_key = self.provider_key(key)?;
        self.check_transport_policy("head")?;
        let output = match self
            .client
            .head_object()
            .bucket(&self.config.bucket)
            .key(&provider_key)
            .send()
            .await
        {
            Ok(output) => output,
            Err(err) if is_missing_error(&err) => return Ok(None),
            Err(err) => return Err(map_s3_error(err)),
        };

        Ok(Some(BlobMetadata {
            key: key.to_string(),
            size_bytes: output
                .content_length()
                // A negative provider length is reported as unknown.
                .and_then(|size| u64::try_from(size).ok()),
            sha256_hex: None,
            etag: output.e_tag().map(ToString::to_string),
            last_modified: s3_time(output.last_modified()),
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

        let provider_prefix = self.listing_prefix(prefix)?;
        self.check_transport_policy("list")?;

        let output = self
            .client
            .list_objects_v2()
            .bucket(&self.config.bucket)
            .prefix(provider_prefix)
            .set_continuation_token(continuation)
            .max_keys(i32::try_from(limit).unwrap_or(i32::MAX))
            .send()
            .await
            .map_err(map_s3_error)?;

        // A stored key that is not a valid backend key, such as a folder
        // marker ending in `/`, is skipped; it could not be read back.
        let keys = output
            .contents()
            .iter()
            .filter_map(|object| object.key())
            .filter_map(|key| self.strip_provider_prefix(key))
            .filter(|key| validate_blob_key(key).is_ok())
            .collect();

        Ok(BlobListPage {
            keys,
            next_continuation: output.next_continuation_token().map(ToString::to_string),
        })
    }

    async fn copy_blob(&self, from: &str, to: &str) -> Result<(), StorageError> {
        let from_key = self.provider_key(from)?;
        let to_key = self.provider_key(to)?;
        self.check_transport_policy("copy")?;
        let copy_source = encode_copy_source(&self.config.bucket, &from_key);

        match self
            .client
            .copy_object()
            .bucket(&self.config.bucket)
            .key(to_key)
            .copy_source(copy_source)
            .send()
            .await
        {
            Ok(_) => Ok(()),
            Err(err) if is_missing_error(&err) => Err(StorageError::MissingBlob {
                key: from.to_string(),
            }),
            Err(err) => Err(map_s3_error(err)),
        }
    }

    async fn delete_blob(&self, key: &str) -> Result<(), StorageError> {
        let provider_key = self.provider_key(key)?;
        self.check_transport_policy("delete")?;
        self.client
            .delete_object()
            .bucket(&self.config.bucket)
            .key(provider_key)
            .send()
            .await
            .map_err(map_s3_error)?;
        Ok(())
    }
}

#[async_trait]
impl ObjectStorage for S3StorageBackend {
    async fn put_object(
        &self,
        object: StoredObject,
        bytes: Vec<u8>,
    ) -> Result<StoredObject, StorageError> {
        self.put_blob(
            &object.storage_key,
            StorageByteStream::from_bytes(bytes),
            BlobPutOptions {
                content_type: object.mime_type.clone(),
            },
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

/// Increase later part sizes before exhausting the part-number budget.
/// A known length can trigger larger parts earlier, while an unknown
/// length reserves larger parts near the end. Bound per-request buffering
/// even when a caller supplies an inaccurate size hint.
fn streaming_part_size(number: i32, hint: Option<u64>) -> usize {
    if number > LATE_PART_THRESHOLD {
        return MAX_STREAMING_PART_SIZE;
    }
    // Part one is always the minimum streaming part size.
    let hinted = hint
        .unwrap_or_default()
        .saturating_sub(MULTIPART_PART_SIZE as u64)
        .div_ceil((MAX_PART_NUMBER - 1) as u64)
        .clamp(MULTIPART_PART_SIZE as u64, MAX_STREAMING_PART_SIZE as u64);
    hinted as usize
}

struct UploadPartReader {
    stream: stream::Fuse<crate::BoxedStorageStream>,
    pending: Bytes,
    hasher: Sha256,
    size_bytes: u64,
}

impl UploadPartReader {
    async fn next_part(&mut self, limit: usize) -> Result<Bytes, StorageError> {
        let mut part = Vec::new();
        loop {
            if part.is_empty() && self.pending.len() >= limit {
                return Ok(self.pending.split_to(limit));
            }
            let count = self.pending.len().min(limit - part.len());
            let needed = part.len() + count;
            if needed > part.capacity() {
                // Grow without allocating beyond the reservation for this part.
                let capacity = needed.max((part.capacity() * 2).min(limit));
                part.reserve_exact(capacity - part.len());
            }
            part.extend_from_slice(&self.pending[..count]);
            self.pending.advance(count);
            if part.len() == limit {
                return Ok(Bytes::from(part));
            }
            let Some(chunk) = self.stream.next().await else {
                return Ok(Bytes::from(part));
            };
            let chunk = chunk?;
            self.size_bytes = self.size_bytes.saturating_add(chunk.len() as u64);
            self.hasher.update(&chunk);
            self.pending = chunk;
        }
    }

    fn outcome(self) -> BlobWriteOutcome {
        BlobWriteOutcome {
            size_bytes: self.size_bytes,
            sha256_hex: format!("{:x}", self.hasher.finalize()),
        }
    }
}

#[derive(Debug)]
struct MultipartUploadState {
    upload_id: String,
    completed_parts: Vec<CompletedPart>,
}

/// The service error code of `err`, if the service returned one.
fn service_error_code<E: ProvideErrorMetadata>(err: &SdkError<E, HttpResponse>) -> Option<&str> {
    err.as_service_error().and_then(ProvideErrorMetadata::code)
}

/// The HTTP status of a service error's response.
fn service_error_status<E>(err: &SdkError<E, HttpResponse>) -> Option<u16> {
    match err {
        SdkError::ServiceError(context) => Some(context.raw().status().as_u16()),
        _ => None,
    }
}

fn s3_body(body: ByteStream, size: Option<u64>, error_message: &'static str) -> StorageByteStream {
    let stream: crate::BoxedStorageStream =
        Box::pin(stream::try_unfold(body, move |mut body| async move {
            match body.next().await {
                Some(Ok(chunk)) => Ok(Some((chunk, body))),
                Some(Err(source)) => Err(StorageError::Provider {
                    backend: StorageBackend::S3.as_str().to_string(),
                    message: format!("{error_message}: {source}"),
                    retryable: true,
                }),
                None => Ok(None),
            }
        }));
    match size {
        Some(size) => StorageByteStream::with_size_hint(stream, size),
        None => StorageByteStream::new(stream),
    }
}

/// Whether `err` reports a missing key: the code `NoSuchKey` or `NotFound`,
/// or a 404 without a code, as a body-less HEAD response returns. Another
/// coded 404, such as `NoSuchBucket`, is a provider error.
pub(crate) fn is_missing_error<E: ProvideErrorMetadata>(err: &SdkError<E, HttpResponse>) -> bool {
    match service_error_code(err) {
        Some(code) => matches!(code, "NoSuchKey" | "NotFound"),
        None => service_error_status(err) == Some(404),
    }
}

/// The typed, non-retryable failure of a conditional create whose
/// capability could not be verified. The message is fixed: the probe's own
/// error stays in the backend's diagnostics, not in this error.
fn conditional_create_unverified(error: StorageError) -> StorageError {
    let message = match error {
        StorageError::UnsupportedOperation { .. } => {
            "the provider ignored If-None-Match: *, so conditional creates are not exclusive"
        }
        _ => "the conditional-create probe did not complete, so exclusivity is unverified",
    };
    StorageError::RemoteProvider {
        backend: StorageBackend::S3.as_str().to_string(),
        kind: crate::StorageProviderErrorKind::ConditionalCreateUnverified,
        operation: "conditional_create_probe".to_string(),
        message: message.to_string(),
        retryable: false,
    }
}

/// A configuration override that disables the SDK's automatic retries, for
/// requests that must not be replayed once they may have reached the server.
pub(crate) fn single_attempt_config() -> S3ConfigBuilder {
    S3ConfigBuilder::new().retry_config(RetryConfig::disabled())
}

/// Maps the failure of a single-attempt conditional create (`If-None-Match:
/// *`) other than a failed condition.
///
/// Only a request that was never sent, or that the server answered with a
/// client error (HTTP 4xx), certainly created nothing; it keeps the ordinary
/// classification. Any other failure, such as a lost or unreadable response,
/// a timeout, a transport failure after sending, or a server error, may have
/// created the object, so it is a non-retryable
/// [`StorageError::SingleAttemptFailed`].
fn conditional_create_error<E>(err: SdkError<E, HttpResponse>) -> StorageError
where
    E: ProvideErrorMetadata + std::error::Error + 'static,
{
    let refused = matches!(err, SdkError::ConstructionFailure(_))
        || service_error_status(&err).is_some_and(|status| (400..500).contains(&status));
    let error = map_s3_error(err);
    if refused {
        error
    } else {
        StorageError::single_attempt(error)
    }
}

/// Whether `err` reports a failed `If-None-Match` condition.
fn is_precondition_failed<E: ProvideErrorMetadata>(err: &SdkError<E, HttpResponse>) -> bool {
    service_error_code(err) == Some("PreconditionFailed") || service_error_status(err) == Some(412)
}

/// Converts an S3 `Last-Modified` time; a time outside the supported range
/// is reported as unknown.
fn s3_time(time: Option<&aws_sdk_s3::primitives::DateTime>) -> Option<OffsetDateTime> {
    time.and_then(|time| OffsetDateTime::from_unix_timestamp_nanos(time.as_nanos()).ok())
}

/// Maps an SDK error to a provider error. Retryability comes from the error
/// kind, the HTTP status and the service error code, never from message
/// text, and the message is a bounded summary, never the SDK's debug output.
pub(crate) fn map_s3_error<E>(err: SdkError<E, HttpResponse>) -> StorageError
where
    E: ProvideErrorMetadata + std::error::Error + 'static,
{
    let (message, retryable) = match &err {
        SdkError::ServiceError(context) => {
            let status = context.raw().status().as_u16();
            let code = context.err().code();
            let mut message = format!(
                "S3 service error {} (HTTP {status}",
                bounded_text(code.unwrap_or("without an error code"))
            );
            if let Some(request_id) = context.raw().headers().get("x-amz-request-id") {
                message.push_str(", request id ");
                message.push_str(&bounded_text(request_id));
            }
            message.push(')');
            if let Some(text) = context.err().message().filter(|text| !text.is_empty()) {
                message.push_str(": ");
                message.push_str(&bounded_text(text));
            }
            (message, is_retryable_service_error(status, code))
        }
        SdkError::TimeoutError(_) => ("S3 request timed out".to_string(), true),
        SdkError::DispatchFailure(failure) => (
            format!(
                "S3 request could not be sent: {}",
                bounded_text(&DisplayErrorContext(&err).to_string())
            ),
            !failure.is_user(),
        ),
        SdkError::ResponseError(_) => (
            format!(
                "S3 response could not be read: {}",
                bounded_text(&DisplayErrorContext(&err).to_string())
            ),
            true,
        ),
        SdkError::ConstructionFailure(_) => (
            format!(
                "S3 request could not be built: {}",
                bounded_text(&DisplayErrorContext(&err).to_string())
            ),
            false,
        ),
        _ => ("S3 request failed".to_string(), false),
    };
    StorageError::Provider {
        backend: StorageBackend::S3.as_str().to_string(),
        message,
        retryable,
    }
}

/// Server failures, throttling and request timeouts may succeed on a retry.
fn is_retryable_service_error(status: u16, code: Option<&str>) -> bool {
    status >= 500
        || status == 429
        || matches!(
            code,
            Some(
                "SlowDown"
                    | "Throttling"
                    | "ThrottlingException"
                    | "RequestLimitExceeded"
                    | "RequestTimeout"
                    | "RequestTimeoutException"
                    | "InternalError"
                    | "ServiceUnavailable"
                    | "OperationAborted"
                    | "ConditionalRequestConflict"
            )
        )
}

/// At most [`MAX_S3_ERROR_TEXT_CHARS`] characters of `text`, with control
/// characters replaced by spaces.
fn bounded_text(text: &str) -> String {
    let mut bounded: String = text
        .chars()
        .take(MAX_S3_ERROR_TEXT_CHARS)
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    if text.chars().nth(MAX_S3_ERROR_TEXT_CHARS).is_some() {
        bounded.push('…');
    }
    bounded
}

fn build_s3_client(
    config: &S3StorageConfig,
    connect_timeout: Duration,
    read_timeout: Duration,
    operation_attempt_timeout: Duration,
) -> Client {
    let credentials = Credentials::new(
        config.access_key_id.clone(),
        config.secret_access_key.expose_secret(),
        None,
        None,
        "graphql-orm-storage",
    );
    let timeout_config = TimeoutConfig::builder()
        .connect_timeout(connect_timeout)
        .read_timeout(read_timeout)
        .operation_attempt_timeout(operation_attempt_timeout)
        .build();
    let s3_config = S3ConfigBuilder::new()
        .region(Region::new(config.region.clone()))
        .credentials_provider(credentials)
        .endpoint_url(config.endpoint_url.clone())
        .force_path_style(config.path_style)
        .timeout_config(timeout_config)
        .build();
    Client::from_conf(s3_config)
}

/// Percent-encodes `bucket` and `key` for the S3 `x-amz-copy-source` header.
///
/// Every byte outside RFC 3986 unreserved characters (`A-Z`, `a-z`, `0-9`, `-`,
/// `_`, `.`, `~`) is encoded as uppercase `%XX`, while `/` path separators in
/// `key` are preserved. This prevents query strings (such as `?versionId=`),
/// fragments, percent signs, spaces, and non-ASCII bytes in a source key from
/// altering copy-source parsing.
fn encode_copy_source(bucket: &str, key: &str) -> String {
    let mut encoded = String::with_capacity(bucket.len() + 1 + key.len());
    percent_encode_segment(&mut encoded, bucket);
    encoded.push('/');
    for (index, segment) in key.split('/').enumerate() {
        if index > 0 {
            encoded.push('/');
        }
        percent_encode_segment(&mut encoded, segment);
    }
    encoded
}

fn percent_encode_segment(out: &mut String, input: &str) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0F) as usize] as char);
        }
    }
}

/// Validates and normalizes an S3 endpoint URL for capacity binding.
///
/// Fails closed if the endpoint is malformed or contains URL userinfo (`@`),
/// query strings (`?`), fragments (`#`), backslashes (`\`), or whitespace so
/// embedded credentials or signed query parameters can never leak into
/// [`StorageCapacityBinding::destination`](crate::StorageCapacityBinding::destination).
fn validate_and_normalize_s3_endpoint_url(endpoint: &str) -> Result<String, StorageError> {
    let invalid = |message: &'static str| StorageError::RemoteProvider {
        backend: StorageBackend::S3.as_str().to_string(),
        kind: crate::StorageProviderErrorKind::Protocol,
        operation: "observe_capacity".to_string(),
        message: message.to_string(),
        retryable: false,
    };

    let trimmed = endpoint.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(invalid(
            "S3 endpoint URL is empty or contains invalid characters",
        ));
    }
    let Some((raw_scheme, rest)) = trimmed.split_once("://") else {
        return Err(invalid(
            "S3 endpoint URL must include an http:// or https:// scheme",
        ));
    };
    let scheme = raw_scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return Err(invalid("S3 endpoint URL must use http:// or https://"));
    }
    // Reject any userinfo (`@`, even when a password contains `/`), query
    // string (`?`), fragment (`#`), or backslash authority-confusion sequence
    // anywhere in the URL.
    if rest.contains(['@', '?', '#', '\\']) {
        return Err(invalid(
            "S3 endpoint URL must not include userinfo, query strings, or fragments",
        ));
    }

    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err(invalid("S3 endpoint URL is missing a host"));
    }

    validate_s3_authority(authority)
        .map_err(|()| invalid("S3 endpoint URL has an invalid host or port"))?;

    let host_port = authority.to_ascii_lowercase();
    let path = path.trim_end_matches('/');
    Ok(format!("{scheme}://{host_port}{path}"))
}

fn validate_s3_authority(authority: &str) -> Result<(), ()> {
    if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6, remainder)) = after_open.split_once(']') else {
            return Err(());
        };
        ipv6.parse::<std::net::Ipv6Addr>().map_err(|_| ())?;
        if let Some(port) = remainder.strip_prefix(':') {
            return validate_port(port);
        }
        return if remainder.is_empty() {
            Ok(())
        } else {
            Err(())
        };
    }

    if authority.contains(['[', ']']) {
        return Err(());
    }

    let host = match authority.split_once(':') {
        Some((host, port)) => {
            if port.contains(':') {
                return Err(());
            }
            validate_port(port)?;
            host
        }
        None => authority,
    };

    if host.is_empty()
        || host.starts_with('.')
        || host.contains("..")
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.'))
    {
        return Err(());
    }
    Ok(())
}

fn validate_port(port: &str) -> Result<(), ()> {
    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(());
    }
    let parsed = port.parse::<u16>().map_err(|_| ())?;
    if parsed == 0 {
        return Err(());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn streaming_part_sizes_reserve_part_numbers_for_larger_objects() {
        let large = 100 * 1024 * 1024 * 1024;
        assert_eq!(streaming_part_size(2, None), MULTIPART_PART_SIZE);
        assert!(streaming_part_size(2, Some(large)) > MULTIPART_PART_SIZE);
        assert_eq!(
            streaming_part_size(LATE_PART_THRESHOLD + 1, None),
            MAX_STREAMING_PART_SIZE
        );
        assert_eq!(
            streaming_part_size(2, Some(u64::MAX)),
            MAX_STREAMING_PART_SIZE
        );
    }

    #[tokio::test]
    async fn native_s3_body_preserves_the_frame_and_its_byte_hint() {
        let bytes = Bytes::from(vec![7; 80 * 1024]);
        let body = s3_body(
            ByteStream::from(bytes.clone()),
            Some(bytes.len() as u64),
            "read",
        );
        assert_eq!(body.size_hint(), Some(bytes.len() as u64));
        let mut stream = body.into_inner();
        assert_eq!(stream.next().await.unwrap().unwrap(), bytes);
        assert!(stream.next().await.is_none());
    }

    use super::*;

    #[test]
    fn encode_copy_source_percent_encodes_segments_and_preserves_slashes() {
        assert_eq!(
            encode_copy_source("my-bucket", "plain/path_1-2.3~4"),
            "my-bucket/plain/path_1-2.3~4"
        );
        assert_eq!(
            encode_copy_source("my-bucket", "docs/file?versionId=old123"),
            "my-bucket/docs/file%3FversionId%3Dold123"
        );
        assert_eq!(
            encode_copy_source("my-bucket", "a/b#c%20+d e"),
            "my-bucket/a/b%23c%2520%2Bd%20e"
        );
        assert_eq!(
            encode_copy_source("my-bucket", "café/日本語.txt"),
            "my-bucket/caf%C3%A9/%E6%97%A5%E6%9C%AC%E8%AA%9E.txt"
        );
        assert_eq!(
            encode_copy_source("bucket?v=1", "key"),
            "bucket%3Fv%3D1/key"
        );
    }

    #[test]
    fn s3_backend_configures_default_and_custom_timeouts() {
        let config = S3StorageConfig {
            endpoint_url: "https://s3.example.test".to_string(),
            region: "us-east-1".to_string(),
            bucket: "bucket".to_string(),
            key_prefix: None,
            access_key_id: "access".to_string(),
            secret_access_key: "secret".into(),
            path_style: true,
        };
        let backend = S3StorageBackend::new(config.clone());
        let timeouts = backend
            .client
            .config()
            .timeout_config()
            .expect("default timeout config");
        assert_eq!(timeouts.connect_timeout(), Some(DEFAULT_S3_CONNECT_TIMEOUT));
        assert_eq!(timeouts.read_timeout(), Some(DEFAULT_S3_READ_TIMEOUT));
        assert_eq!(
            timeouts.operation_attempt_timeout(),
            Some(DEFAULT_S3_OPERATION_ATTEMPT_TIMEOUT)
        );

        let custom = S3StorageBackend::new(config)
            .with_connect_timeout(Duration::from_secs(3))
            .with_read_timeout(Duration::from_secs(15))
            .with_operation_attempt_timeout(Duration::from_secs(45));
        let timeouts = custom
            .client
            .config()
            .timeout_config()
            .expect("custom timeout config");
        assert_eq!(timeouts.connect_timeout(), Some(Duration::from_secs(3)));
        assert_eq!(timeouts.read_timeout(), Some(Duration::from_secs(15)));
        assert_eq!(
            timeouts.operation_attempt_timeout(),
            Some(Duration::from_secs(45))
        );
    }

    #[test]
    fn validate_and_normalize_s3_endpoint_url_accepts_safe_endpoints_and_rejects_unsafe_ones() {
        assert_eq!(
            validate_and_normalize_s3_endpoint_url("HTTPS://S3.Example.Test/").unwrap(),
            "https://s3.example.test"
        );
        assert_eq!(
            validate_and_normalize_s3_endpoint_url("https://s3.example.test:8443/minio/").unwrap(),
            "https://s3.example.test:8443/minio"
        );
        assert_eq!(
            validate_and_normalize_s3_endpoint_url("http://127.0.0.1:9000").unwrap(),
            "http://127.0.0.1:9000"
        );
        assert_eq!(
            validate_and_normalize_s3_endpoint_url("https://[::1]:9000/").unwrap(),
            "https://[::1]:9000"
        );

        for bad in [
            "",
            "s3.example.com",
            "ftp://s3.example.com",
            "https://",
            "https://u:p@s3.example.com",
            "https://u:pa/ss@s3.example.com",
            "https://u:80/ss@s3.example.com",
            "https://@s3.example.com",
            "https://u:pass\\@s3.example.com",
            "https://s3.example.com?query=1",
            "https://s3.example.com/base?X-Amz-Security-Token=abc",
            "https://s3.example.com#frag",
            "https://s3.example.com/base#frag",
            "https://s3.example.com:0",
            "https://s3.example.com:notaport",
            "https://[::1",
        ] {
            let err = validate_and_normalize_s3_endpoint_url(bad)
                .expect_err(&format!("expected rejection for {bad:?}"));
            assert!(!err.is_retryable());
        }
    }
}

#[cfg(test)]
mod pqc_tls_tests {
    use std::io::Write;
    use std::sync::Arc;
    use std::time::Duration;

    use rustls::NamedGroup;
    use rustls::crypto::{CryptoProvider, SupportedKxGroup};

    use crate::{BlobStore, S3StorageBackend, S3StorageConfig};

    async fn negotiate_s3_client_against_local_server(
        server_kx_groups: Vec<&'static dyn SupportedKxGroup>,
    ) -> NamedGroup {
        let generated =
            rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).expect("test cert");
        let certificate = rustls::pki_types::CertificateDer::from(generated.cert.der().to_vec());
        let key =
            rustls::pki_types::PrivateKeyDer::Pkcs8(generated.key_pair.serialize_der().into());
        let provider = CryptoProvider {
            kx_groups: server_kx_groups,
            ..rustls::crypto::aws_lc_rs::default_provider()
        };
        let server_config = Arc::new(
            rustls::ServerConfig::builder_with_provider(Arc::new(provider))
                .with_safe_default_protocol_versions()
                .expect("server protocol versions")
                .with_no_client_auth()
                .with_single_cert(vec![certificate], key)
                .expect("server certificate"),
        );

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let port = listener.local_addr().expect("address").port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("S3 client connects");
            // Drop the listener immediately so any SDK retry fails fast after
            // this handshake completes.
            drop(listener);
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("read timeout");
            stream
                .set_write_timeout(Some(Duration::from_secs(5)))
                .expect("write timeout");
            let mut connection =
                rustls::ServerConnection::new(server_config).expect("server connection");
            // Drive the handshake until the client finishes key exchange and
            // rejects the untrusted self-signed certificate.
            let mut io_result = Ok((0, 0));
            while connection.is_handshaking() {
                io_result = connection.complete_io(&mut stream);
                if io_result.is_err() {
                    break;
                }
            }
            let _ = stream.flush();
            let negotiated = connection
                .negotiated_key_exchange_group()
                .expect("negotiated key exchange group")
                .name();
            if let Err(error) = io_result
                && let Some(rustls::Error::AlertReceived(alert)) =
                    error.get_ref().and_then(|inner| inner.downcast_ref())
            {
                assert!(
                    matches!(
                        alert,
                        rustls::AlertDescription::BadCertificate
                            | rustls::AlertDescription::UnknownCA
                            | rustls::AlertDescription::CertificateUnknown
                    ),
                    "expected certificate verification alert after key exchange, got {alert:?}"
                );
            }
            negotiated
        });

        let backend = S3StorageBackend::new(S3StorageConfig {
            endpoint_url: format!("https://127.0.0.1:{port}"),
            region: "us-east-1".to_string(),
            bucket: "pqc-tls-test".to_string(),
            key_prefix: None,
            access_key_id: "test-access-key".to_string(),
            secret_access_key: "test-secret-key".into(),
            path_style: true,
        })
        .with_connect_timeout(Duration::from_secs(5))
        .with_read_timeout(Duration::from_secs(5))
        .with_operation_attempt_timeout(Duration::from_secs(5));

        let result = backend.head_blob("probe").await;
        assert!(
            result.is_err(),
            "S3 client must refuse an untrusted self-signed certificate"
        );
        server.join().expect("server thread")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn s3_client_prefers_x25519mlkem768_key_exchange() {
        // Put classical X25519 first on the server with default client-order
        // preference so X25519MLKEM768 is negotiated only when the client
        // prefers it over X25519.
        let negotiated = negotiate_s3_client_against_local_server(vec![
            rustls::crypto::aws_lc_rs::kx_group::X25519,
            rustls::crypto::aws_lc_rs::kx_group::X25519MLKEM768,
        ])
        .await;
        assert_eq!(negotiated, NamedGroup::X25519MLKEM768);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn s3_client_falls_back_to_classical_x25519_key_exchange() {
        let negotiated = negotiate_s3_client_against_local_server(vec![
            rustls::crypto::aws_lc_rs::kx_group::X25519,
        ])
        .await;
        assert_eq!(negotiated, NamedGroup::X25519);
    }
}
