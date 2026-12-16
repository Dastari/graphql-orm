//! Sealed `goms2` scan cursors, the scan configuration and the scan page types.
//!
//! # Documentation of the GraphQL types
//!
//! [`AuthorizedScanInput`], [`ScanStatus`] and [`ScanPageInfo`] derive
//! `async_graphql::InputObject`, `Enum` or `SimpleObject`, which copies doc comments into the
//! exported schema. Their undocumented fields and variants carry a narrow
//! `#[allow(missing_docs)]` and no doc comments, so the SDL stays unchanged. They are described
//! here instead.
//!
//! - [`AuthorizedScanInput`] fields:
//!   - `after`: the opaque `continuation` of the previous page, or absent for the first page. It
//!     is authenticated, expiring and bound to the caller, entity, order and filter before any
//!     row is read; anything else is refused with a uniform cursor error.
//!   - `limit`: the number of authorized rows wanted. It must be positive (otherwise
//!     `INVALID_INPUT`). A limit above the maximum page limit (or the query's own maximum) is
//!     reduced for a GraphQL client, or refused when the host opted into refusal, and is an
//!     error for a trusted Rust caller. Omitted, the default page size applies.
//!   - `include_total_count` (default `false`): ask for the exact number of matching rows. It is
//!     only available when SQL alone fully authorizes the rows; otherwise the request fails with
//!     `INVALID_INPUT` before any row is fetched.
//! - [`ScanStatus`] variants:
//!   - `Exhausted`: the scan reached the end of the matching rows, so no further candidate
//!     exists.
//!   - `PageFull`: the page holds the requested number of rows; more may follow.
//!   - `BudgetExhausted`: the scan examined its maximum number of candidate rows before the page
//!     filled. The page may hold few rows or none, and says nothing about whether more
//!     authorized rows exist; resume with the continuation.
//! - [`ScanPageInfo`]: `status` is the [`ScanStatus`]; `continuation` and `total_count` keep
//!   their own descriptions. `continuation` is absent only when the status is `Exhausted`.

use super::super::*;
use super::keyset::{
    AuthorizedKeysetEntity, bind_keyset_fingerprint, bind_keyset_fingerprint_with_clock,
};
use crate::db::Database;
use crate::graphql::errors::{OrmErrorCode, OrmPublicError};
use crate::graphql::pagination::*;
use std::time::Duration;

/// Default key identifier used by [`AuthorizedScanConfig::new`].
pub const AUTHORIZED_SCAN_DEFAULT_KEY_ID: &str = "default";
/// Default scan cursor lifetime (matches [`AUTHORIZED_PAGE_DEFAULT_CURSOR_TTL`]).
pub const AUTHORIZED_SCAN_DEFAULT_CURSOR_TTL: Duration = AUTHORIZED_PAGE_DEFAULT_CURSOR_TTL;
/// Default scan cursor size bound, in bytes (matches
/// [`AUTHORIZED_PAGE_DEFAULT_MAX_CURSOR_BYTES`]).
pub const AUTHORIZED_SCAN_DEFAULT_MAX_CURSOR_BYTES: usize =
    AUTHORIZED_PAGE_DEFAULT_MAX_CURSOR_BYTES;

/// Codec version 2 token prefix for caller-bound, expiring scan cursors.
const SCAN_TOKEN_PREFIX: &str = "goms2";
/// Domain separator authenticated with every version 2 scan cursor.
const SCAN_AAD_DOMAIN: &[u8] = b"graphql-orm/authorized-scan/v2";

/// Server-authored host binding component for `goms2` authorized scan cursors.
///
/// Wraps an [`AuthorizedPageBinding`] built from trusted server state (never
/// GraphQL arguments, client-controlled headers, or other browser values). Use
/// this when a host identifies callers or scopes visibility through custom
/// request context data or external server state beyond the built-in ORM
/// identity types (`AuthSubject`, `DbAuthContext`, `SystemAccess`).
///
/// Attach it on a GraphQL request with
/// `Request::data(ScanCursorBinding::new(binding))`, on a query with
/// [`EntityQuery::with_scan_cursor_binding`], or on a scoped repository handle
/// with [`Database::with_scan_cursor_binding`]. Hosts that prefer a centralized
/// extractor can instead configure [`AuthorizedScanConfig::with_binding_fn`].
///
/// `Debug` output is redacted.
#[derive(Clone, PartialEq, Eq)]
pub struct ScanCursorBinding(AuthorizedPageBinding);

impl ScanCursorBinding {
    /// Wrap a server-authored [`AuthorizedPageBinding`] for `goms2` scan cursors.
    pub fn new(binding: AuthorizedPageBinding) -> Self {
        Self(binding)
    }

    /// Construct from canonical server-authored bytes (1 to
    /// [`AUTHORIZED_PAGE_MAX_BINDING_BYTES`] bytes).
    pub fn from_bytes(bytes: impl AsRef<[u8]>) -> Result<Self, AuthorizedPageBindingError> {
        AuthorizedPageBinding::from_bytes(bytes).map(Self)
    }

    /// Borrow the underlying [`AuthorizedPageBinding`].
    pub fn binding(&self) -> &AuthorizedPageBinding {
        &self.0
    }

    /// Unwrap the underlying [`AuthorizedPageBinding`].
    pub fn into_inner(self) -> AuthorizedPageBinding {
        self.0
    }
}

impl From<AuthorizedPageBinding> for ScanCursorBinding {
    fn from(binding: AuthorizedPageBinding) -> Self {
        Self::new(binding)
    }
}

impl std::fmt::Debug for ScanCursorBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ScanCursorBinding([redacted])")
    }
}

type ScanCursorBindingHook = dyn Fn(
        Option<&async_graphql::Context<'_>>,
        Option<&DbAuthContext>,
    ) -> async_graphql::Result<Option<AuthorizedPageBinding>>
    + Send
    + Sync;

/// Server-owned scan bounds, cursor sealing keys, and cursor lifetime.
///
/// Scan endpoints are disabled until installed on a [`Database`]. Continuations
/// use the `goms2` AEAD codec, authenticating the active key identifier, query
/// surface (`graphql` vs `repository`), entity name, keyset order, filter
/// identities, optional [`PolicyClock`], ORM identity and grant fields
/// (`AuthSubject`, `DbAuthContext`, and `SystemAccess` from request context or
/// [`Database::system_access`]), and any host-contributed [`ScanCursorBinding`]
/// or [`Self::with_binding_fn`] bytes into the associated data, while enforcing
/// [`Self::cursor_ttl`].
///
/// On the GraphQL surface (`ctx = Some(...)`), a scan fails closed with
/// `AUTHORIZATION_MISCONFIGURED` if neither an ORM identity nor a host binding
/// is present (matching [`AuthorizedPageConfig`], which requires a non-empty
/// binding). Cursors are positions, never credentials: every page still
/// re-evaluates entity, row, and field authorization. `Debug` output shows no
/// key material.
#[derive(Clone)]
pub struct AuthorizedScanConfig {
    /// Rows requested from the database per batch. Each batch is also capped by the
    /// scan budget left and by the rows the page still needs. Must be non-zero:
    /// [`Self::with_keys`] also requires it not to exceed `max_scanned_rows`, but
    /// [`Self::new`] does not check, and a scan with a zero value fails with
    /// `AUTHORIZATION_MISCONFIGURED`.
    pub batch_size: u32,
    /// Upper bound on the candidate rows one scan page examines, visible or not. When
    /// it is reached before the page fills, the page ends with
    /// [`ScanStatus::BudgetExhausted`] and a continuation. Must be non-zero (see
    /// `batch_size` for how it is checked).
    pub max_scanned_rows: u32,
    keys: AuthorizedPageKeys,
    cursor_ttl: Duration,
    max_cursor_bytes: usize,
    binding_fn: Option<std::sync::Arc<ScanCursorBindingHook>>,
}
impl std::fmt::Debug for AuthorizedScanConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthorizedScanConfig")
            .field("batch_size", &self.batch_size)
            .field("max_scanned_rows", &self.max_scanned_rows)
            .field("keys", &self.keys)
            .field("cursor_ttl", &self.cursor_ttl)
            .field("max_cursor_bytes", &self.max_cursor_bytes)
            .field("has_binding_fn", &self.binding_fn.is_some())
            .finish_non_exhaustive()
    }
}
impl AuthorizedScanConfig {
    /// Use a secret randomly generated 32-byte key, shared by server instances
    /// that need to accept one another's cursors.
    ///
    /// Seals cursors under [`AUTHORIZED_SCAN_DEFAULT_KEY_ID`] with
    /// [`AUTHORIZED_SCAN_DEFAULT_CURSOR_TTL`] and
    /// [`AUTHORIZED_SCAN_DEFAULT_MAX_CURSOR_BYTES`]. For zero-downtime key
    /// rotation, construct with [`Self::with_keys`].
    pub fn new(key: [u8; 32], batch_size: u32, max_scanned_rows: u32) -> Self {
        Self {
            batch_size,
            max_scanned_rows,
            keys: AuthorizedPageKeys::new(AUTHORIZED_SCAN_DEFAULT_KEY_ID, key)
                .expect("default scan key identifier is valid"),
            cursor_ttl: AUTHORIZED_SCAN_DEFAULT_CURSOR_TTL,
            max_cursor_bytes: AUTHORIZED_SCAN_DEFAULT_MAX_CURSOR_BYTES,
            binding_fn: None,
        }
    }

    /// Configure scan bounds with a rotatable [`AuthorizedPageKeys`] key ring.
    ///
    /// The active key seals new `goms2` cursors while accepted older keys
    /// continue to open in-flight cursors until removed. Both `batch_size` and
    /// `max_scanned_rows` must be non-zero, and `batch_size` cannot exceed
    /// `max_scanned_rows`.
    pub fn with_keys(
        keys: AuthorizedPageKeys,
        batch_size: u32,
        max_scanned_rows: u32,
    ) -> Result<Self, AuthorizedPageConfigError> {
        if batch_size == 0 || batch_size > max_scanned_rows {
            return Err(AuthorizedPageConfigError::InvalidBound);
        }
        Ok(Self {
            batch_size,
            max_scanned_rows,
            keys,
            cursor_ttl: AUTHORIZED_SCAN_DEFAULT_CURSOR_TTL,
            max_cursor_bytes: AUTHORIZED_SCAN_DEFAULT_MAX_CURSOR_BYTES,
            binding_fn: None,
        })
    }

    /// Attach a server-side hook that contributes an extra
    /// [`AuthorizedPageBinding`] component to every `goms2` scan cursor on both
    /// the GraphQL (`ctx = Some(...)`) and repository (`ctx = None`) surfaces.
    ///
    /// Use this when the host identifies callers or scopes visibility through
    /// custom GraphQL context data (for example a host-defined `CurrentUser` or
    /// `TenantId` type) or external server state (such as a workspace, snapshot
    /// generation, or policy revision) beyond the built-in ORM identity types.
    /// Return `Ok(Some(binding))` to authenticate those server-authored bytes
    /// into the cursor, `Ok(None)` when no extra component applies, or an error
    /// to refuse the scan before reading rows.
    pub fn with_binding_fn<F>(mut self, f: F) -> Self
    where
        F: Fn(
                Option<&async_graphql::Context<'_>>,
                Option<&DbAuthContext>,
            ) -> async_graphql::Result<Option<AuthorizedPageBinding>>
            + Send
            + Sync
            + 'static,
    {
        self.binding_fn = Some(std::sync::Arc::new(f));
        self
    }

    /// How long a scan continuation stays usable after the page that issued it.
    ///
    /// Must be at least one millisecond and at most
    /// [`AUTHORIZED_PAGE_CURSOR_TTL_CEILING`].
    pub fn with_cursor_ttl(mut self, ttl: Duration) -> Result<Self, AuthorizedPageConfigError> {
        if ttl.as_millis() == 0 || ttl > AUTHORIZED_PAGE_CURSOR_TTL_CEILING {
            return Err(AuthorizedPageConfigError::InvalidBound);
        }
        self.cursor_ttl = ttl;
        Ok(self)
    }

    /// Longest scan cursor accepted or issued, in bytes: 256 to
    /// [`AUTHORIZED_PAGE_CURSOR_BYTES_CEILING`].
    pub fn with_max_cursor_bytes(
        mut self,
        bytes: usize,
    ) -> Result<Self, AuthorizedPageConfigError> {
        if !(256..=AUTHORIZED_PAGE_CURSOR_BYTES_CEILING).contains(&bytes) {
            return Err(AuthorizedPageConfigError::InvalidBound);
        }
        self.max_cursor_bytes = bytes;
        Ok(self)
    }

    /// Lifetime of each scan continuation.
    pub fn cursor_ttl(&self) -> Duration {
        self.cursor_ttl
    }

    /// Longest scan cursor accepted or issued, in bytes.
    pub fn max_cursor_bytes(&self) -> usize {
        self.max_cursor_bytes
    }

    pub(super) fn scan_fingerprint<T: AuthorizedKeysetEntity>(
        filter_identities: &[String],
        clock: Option<PolicyClock>,
    ) -> String {
        bind_keyset_fingerprint_with_clock(
            None,
            &format!("scan:{}:{}", T::entity_name(), T::KEYSET_FINGERPRINT),
            filter_identities,
            clock,
        )
    }

    pub(super) fn encode<T: AuthorizedKeysetEntity>(
        &self,
        binding: &AuthorizedPageBinding,
        values: Vec<KeysetValue>,
        filter_identities: &[String],
        clock: Option<PolicyClock>,
    ) -> async_graphql::Result<String> {
        self.encode_at(
            binding,
            T::entity_name(),
            &Self::scan_fingerprint::<T>(filter_identities, clock),
            values,
            super::super::authorized_page::now_ms(),
        )
    }

    pub(super) fn decode<T: AuthorizedKeysetEntity>(
        &self,
        binding: &AuthorizedPageBinding,
        cursor: &str,
        filter_identities: &[String],
        clock: Option<PolicyClock>,
    ) -> async_graphql::Result<Vec<KeysetValue>> {
        self.decode_at(
            binding,
            T::entity_name(),
            &Self::scan_fingerprint::<T>(filter_identities, clock),
            T::KEYSET_ORDER.len(),
            cursor,
            super::super::authorized_page::now_ms(),
        )
    }

    pub(super) fn encode_at(
        &self,
        binding: &AuthorizedPageBinding,
        entity: &str,
        fingerprint: &str,
        values: Vec<KeysetValue>,
        now_ms: u64,
    ) -> async_graphql::Result<String> {
        super::super::authorized_page::seal_token_at(
            &self.keys,
            SCAN_TOKEN_PREFIX,
            SCAN_AAD_DOMAIN,
            self.max_cursor_bytes,
            self.cursor_ttl,
            binding,
            entity,
            fingerprint,
            values,
            now_ms,
        )
    }

    pub(super) fn decode_at(
        &self,
        binding: &AuthorizedPageBinding,
        entity: &str,
        fingerprint: &str,
        expected_values: usize,
        cursor: &str,
        now_ms: u64,
    ) -> async_graphql::Result<Vec<KeysetValue>> {
        super::super::authorized_page::open_token_at(
            &self.keys,
            SCAN_TOKEN_PREFIX,
            SCAN_AAD_DOMAIN,
            self.max_cursor_bytes,
            binding,
            entity,
            fingerprint,
            expected_values,
            cursor,
            now_ms,
        )
        // Every refusal (binding mismatch, expiry, removed/unknown key,
        // tampering, legacy goms1 cursor, or garbage) maps to the exact same
        // public error so no oracle distinguishes them.
        .map_err(|_| OrmPublicError::new(OrmErrorCode::CursorInvalid).into_graphql_error())
    }
}

fn hash_opt_str(hasher: &mut sha2::Sha256, value: Option<&str>) {
    use sha2::Digest;
    match value {
        Some(value) => {
            hasher.update([1u8]);
            hasher.update((value.len() as u64).to_be_bytes());
            hasher.update(value.as_bytes());
        }
        None => {
            hasher.update([0u8]);
        }
    }
}

fn hash_sorted_str_set(hasher: &mut sha2::Sha256, values: &[String]) {
    use sha2::Digest;
    let mut normalized: Vec<&str> = values.iter().map(String::as_str).collect();
    normalized.sort_unstable();
    normalized.dedup();
    hasher.update((normalized.len() as u64).to_be_bytes());
    for item in normalized {
        hasher.update((item.len() as u64).to_be_bytes());
        hasher.update(item.as_bytes());
    }
}

pub(super) fn hash_scan_subject(subject: &crate::graphql::auth::AuthSubject) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let domain = b"scan-subject-v2";
    let mut hasher = Sha256::new();
    hasher.update((domain.len() as u64).to_be_bytes());
    hasher.update(domain);
    hash_opt_str(&mut hasher, Some(subject.id.as_str()));
    hash_opt_str(&mut hasher, subject.user_id.as_deref());
    hash_opt_str(&mut hasher, subject.tenant_id.as_deref());
    hash_opt_str(&mut hasher, subject.organization_id.as_deref());
    hash_opt_str(&mut hasher, subject.actor_id.as_deref());
    hash_sorted_str_set(&mut hasher, &subject.roles);
    hash_sorted_str_set(&mut hasher, &subject.scopes);
    hasher.finalize().into()
}

pub(super) fn hash_scan_db_auth(db_auth: &DbAuthContext) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let domain = b"scan-db-auth-v2";
    let mut hasher = Sha256::new();
    hasher.update((domain.len() as u64).to_be_bytes());
    hasher.update(domain);
    hash_opt_str(&mut hasher, db_auth.subject.as_deref());
    hash_opt_str(&mut hasher, db_auth.user_id.as_deref());
    hash_opt_str(&mut hasher, db_auth.tenant_id.as_deref());
    hash_opt_str(&mut hasher, db_auth.organization_id.as_deref());
    hash_opt_str(&mut hasher, db_auth.actor_id.as_deref());
    hash_opt_str(&mut hasher, db_auth.policy_version.as_deref());
    hash_sorted_str_set(&mut hasher, &db_auth.roles);
    hash_sorted_str_set(&mut hasher, &db_auth.scopes);
    hasher.finalize().into()
}

pub(super) fn hash_scan_system_access(system: &crate::graphql::auth::SystemAccess) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let domain = b"scan-system-v2";
    let mut hasher = Sha256::new();
    hasher.update((domain.len() as u64).to_be_bytes());
    hasher.update(domain);
    hash_opt_str(&mut hasher, Some(system.name.as_str()));
    hash_sorted_str_set(&mut hasher, &system.capabilities);
    hasher.finalize().into()
}

pub(super) fn hash_scan_host_binding(binding: &AuthorizedPageBinding) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let domain = b"scan-host-binding-v1";
    let bytes = binding.as_bytes();
    let mut hasher = Sha256::new();
    hasher.update((domain.len() as u64).to_be_bytes());
    hasher.update(domain);
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
    hasher.finalize().into()
}

/// Build the caller binding authenticated into every `goms2` scan cursor.
///
/// Binds surface (`graphql` vs `repository`), ORM identity and grant fields
/// (`AuthSubject`, `DbAuthContext`, and `SystemAccess` from request context and
/// [`Database::system_access`]), and any host-contributed [`ScanCursorBinding`]
/// or [`AuthorizedScanConfig::with_binding_fn`] component. Keeps `token_id`,
/// `session_id`, and `correlation_id` out so cursors survive token refresh.
///
/// On the GraphQL surface (`ctx = Some(...)`), fails closed with
/// `AUTHORIZATION_MISCONFIGURED` if no ORM identity and no host binding is
/// present at all.
pub(super) fn scan_caller_binding<B: OrmBackend>(
    db: &Database<B>,
    config: &AuthorizedScanConfig,
    ctx: Option<&async_graphql::Context<'_>>,
    auth: Option<&DbAuthContext>,
    query_binding: Option<&ScanCursorBinding>,
) -> async_graphql::Result<AuthorizedPageBinding> {
    let surface = if ctx.is_some() {
        "graphql"
    } else {
        "repository"
    };
    let subject = ctx.and_then(|ctx| ctx.data_opt::<crate::graphql::auth::AuthSubject>());
    let ctx_auth = ctx.and_then(|ctx| ctx.data_opt::<DbAuthContext>());
    let ctx_system = ctx.and_then(|ctx| ctx.data_opt::<crate::graphql::auth::SystemAccess>());
    let db_system = db.system_access();
    let host_ctx = ctx
        .and_then(|ctx| ctx.data_opt::<ScanCursorBinding>())
        .map(ScanCursorBinding::binding);
    let host_db = db.scan_cursor_binding().map(ScanCursorBinding::binding);
    let host_query = query_binding.map(ScanCursorBinding::binding);
    let host_fn = match &config.binding_fn {
        Some(hook) => {
            hook(ctx, auth).map_err(crate::graphql::errors::graphql_error_from_callback)?
        }
        None => None,
    };

    let has_identity_or_host_binding = subject.is_some()
        || ctx_auth.is_some()
        || auth.is_some()
        || ctx_system.is_some()
        || db_system.is_some()
        || host_ctx.is_some()
        || host_db.is_some()
        || host_query.is_some()
        || host_fn.is_some();
    if ctx.is_some() && !has_identity_or_host_binding {
        return Err(
            OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured)
                .with_internal(
                    "GraphQL authorized scan requires an ORM identity (AuthSubject, DbAuthContext, or SystemAccess) or a host ScanCursorBinding / AuthorizedScanConfig::with_binding_fn",
                )
                .into_graphql_error(),
        );
    }

    let mut builder = AuthorizedPageBinding::builder().component("surface", surface);
    builder = match subject {
        Some(subject) => builder.component("subject", hash_scan_subject(subject)),
        None => builder.component("subject", b"none"),
    };
    builder = match ctx_auth {
        Some(db_auth) => builder.component("ctx_auth", hash_scan_db_auth(db_auth)),
        None => builder.component("ctx_auth", b"none"),
    };
    builder = match auth {
        Some(db_auth) => builder.component("auth", hash_scan_db_auth(db_auth)),
        None => builder.component("auth", b"none"),
    };
    builder = match ctx_system {
        Some(system) => builder.component("system", hash_scan_system_access(system)),
        None => builder.component("system", b"none"),
    };
    builder = match db_system {
        Some(system) => builder.component("db_system", hash_scan_system_access(system)),
        None => builder.component("db_system", b"none"),
    };
    builder = match host_ctx {
        Some(binding) => builder.component("host_ctx", hash_scan_host_binding(binding)),
        None => builder.component("host_ctx", b"none"),
    };
    builder = match host_db {
        Some(binding) => builder.component("host_db", hash_scan_host_binding(binding)),
        None => builder.component("host_db", b"none"),
    };
    builder = match host_query {
        Some(binding) => builder.component("host_query", hash_scan_host_binding(binding)),
        None => builder.component("host_query", b"none"),
    };
    builder = match host_fn.as_ref() {
        Some(binding) => builder.component("host_fn", hash_scan_host_binding(binding)),
        None => builder.component("host_fn", b"none"),
    };
    Ok(builder
        .build()
        .expect("scan caller binding fits within AuthorizedPageBinding bounds"))
}

/// The continuation codec and bounds of one bounded scan.
pub(super) enum ScanCursors<'a> {
    /// `fetch_authorized_scan`: the `goms2` codec of [`AuthorizedScanConfig`].
    Scan(&'a AuthorizedScanConfig, AuthorizedPageBinding),
    /// `fetch_authorized_page`: the context-bound `gomp1` codec.
    Page(&'a AuthorizedPageConfig, &'a AuthorizedPageBinding),
    /// `fetch_authorized_page` with a cursor-bound server clock (`gomp2` codec).
    PageWithClock(
        &'a AuthorizedPageConfig,
        &'a AuthorizedPageBinding,
        AuthorizedPageClock,
    ),
}
impl ScanCursors<'_> {
    /// `(batch_size, max_scanned_rows)`, both non-zero.
    pub(super) fn bounds(&self) -> (u32, u32) {
        match self {
            Self::Scan(config, _) => (config.batch_size, config.max_scanned_rows),
            Self::Page(config, _) | Self::PageWithClock(config, _, _) => {
                (config.batch_size(), config.max_scanned_rows())
            }
        }
    }
    fn page_fingerprint<T: AuthorizedKeysetEntity>(filter_identities: &[String]) -> String {
        bind_keyset_fingerprint(
            None,
            &format!("page:{}:{}", T::entity_name(), T::KEYSET_FINGERPRINT),
            filter_identities,
        )
    }
    pub(super) fn decode<T: AuthorizedKeysetEntity>(
        &self,
        cursor: &str,
        filter_identities: &[String],
        scan_clock: Option<PolicyClock>,
    ) -> async_graphql::Result<(
        Vec<KeysetValue>,
        Option<PolicyClock>,
        Option<CursorPolicyClock>,
    )> {
        match self {
            Self::Scan(config, binding) => Ok((
                config.decode::<T>(binding, cursor, filter_identities, scan_clock)?,
                scan_clock,
                None,
            )),
            Self::Page(config, binding) => Ok((
                config.open(
                    binding,
                    T::entity_name(),
                    &Self::page_fingerprint::<T>(filter_identities),
                    T::KEYSET_ORDER.len(),
                    cursor,
                )?,
                None,
                None,
            )),
            Self::PageWithClock(config, binding, clock_mode) => {
                let (values, cursor_clock) = config.open_with_clock(
                    binding,
                    T::entity_name(),
                    &Self::page_fingerprint::<T>(filter_identities),
                    T::KEYSET_ORDER.len(),
                    cursor,
                    *clock_mode,
                )?;
                Ok((
                    values,
                    Some(cursor_clock.effective_clock()),
                    Some(cursor_clock),
                ))
            }
        }
    }
    pub(super) fn encode<T: AuthorizedKeysetEntity>(
        &self,
        values: Vec<KeysetValue>,
        filter_identities: &[String],
        effective_clock: Option<PolicyClock>,
    ) -> async_graphql::Result<String> {
        match self {
            Self::Scan(config, binding) => {
                config.encode::<T>(binding, values, filter_identities, effective_clock)
            }
            Self::Page(config, binding) => config.seal(
                binding,
                T::entity_name(),
                &Self::page_fingerprint::<T>(filter_identities),
                values,
            ),
            Self::PageWithClock(config, binding, clock_mode) => {
                let pinned = effective_clock.unwrap_or_else(|| clock_mode.now());
                config.seal_with_clock(
                    binding,
                    T::entity_name(),
                    &Self::page_fingerprint::<T>(filter_identities),
                    values,
                    pinned,
                    clock_mode.now(),
                )
            }
        }
    }
}

/// Forward scan request. Continuations represent underlying scan positions,
/// never visible offsets. Exact totals are available only for complete policies.
#[derive(Clone, Debug, Default, async_graphql::InputObject)]
#[allow(
    missing_docs,
    reason = "async-graphql turns doc comments on this input type's fields into SDL descriptions, which would change reviewed schema output; the module documentation describes them instead"
)]
pub struct AuthorizedScanInput {
    pub after: Option<String>,
    pub limit: Option<i64>,
    #[graphql(default)]
    pub include_total_count: bool,
}

/// Why a scan stopped. Only Exhausted establishes that no further candidate
/// exists. The other states make no claim that another authorized row exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, async_graphql::Enum)]
#[allow(
    missing_docs,
    reason = "async-graphql turns doc comments on this enum's variants into SDL descriptions, which would change reviewed schema output; the module documentation describes them instead"
)]
pub enum ScanStatus {
    Exhausted,
    PageFull,
    BudgetExhausted,
}

#[derive(Clone, Debug, async_graphql::SimpleObject)]
#[graphql(shareable)]
#[allow(
    missing_docs,
    reason = "async-graphql turns doc comments on this object type and its fields into SDL descriptions, which would change reviewed schema output; the module documentation describes it instead"
)]
pub struct ScanPageInfo {
    pub status: ScanStatus,
    /// Resume scanning even if this page returned zero visible rows.
    pub continuation: Option<String>,
    /// Absent unless explicitly requested with fully database-visible policy.
    pub total_count: Option<i64>,
}
/// One page of an authorized scan.
#[derive(Clone, Debug)]
pub struct AuthorizedScanPage<T> {
    /// Authorized rows the scan collected, in keyset order. A page can hold fewer
    /// rows than requested, or none, without the scan being finished; see
    /// [`ScanStatus`].
    pub nodes: Vec<T>,
    /// Why the scan stopped, the continuation to resume it, and the optional total.
    pub page_info: ScanPageInfo,
}

/// Result of [`EntityQuery::fetch_authorized_page_with_clock`], carrying the
/// verified server [`PolicyClock`] under which this page was evaluated and
/// sealed.
#[derive(Clone, Debug)]
pub struct AuthorizedClockPage<T> {
    /// Authorized rows returned for this page.
    pub nodes: Vec<T>,
    /// Page status and signed `gomp2` continuation cursor, if any.
    pub page_info: ScanPageInfo,
    /// Verified server [`PolicyClock`] under which this page was evaluated and sealed.
    pub policy_clock: PolicyClock,
}

impl<T> AuthorizedClockPage<T> {
    /// Wrap every returned node in [`super::super::PinnedClockNode`] bound to
    /// [`Self::policy_clock`], so GraphQL derived scalar getters and child
    /// relation fields evaluate at the page's pinned clock rather than the
    /// current request clock.
    pub fn pinned_nodes(self) -> Vec<super::super::PinnedClockNode<T>> {
        let clock = self.policy_clock;
        self.nodes
            .into_iter()
            .map(|node| super::super::PinnedClockNode::new(node, clock))
            .collect()
    }
}
