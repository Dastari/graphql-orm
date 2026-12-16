//! Context-bound continuation cursors for authorized pages in handwritten
//! resolvers and query builders.
//!
//! [`EntityQuery::fetch_authorized_page`](super::EntityQuery::fetch_authorized_page)
//! runs the same bounded, re-authorized scan as `fetch_authorized_scan`. Its
//! continuation is sealed by this module with a service-owned key and is
//! accepted only under the server-authored [`AuthorizedPageBinding`] it was
//! issued under.
use super::PolicyClock;
use crate::graphql::errors::{OrmErrorCode, OrmPublicError};
use crate::graphql::pagination::{KeysetValue, decode_keyset_cursor, encode_keyset_cursor};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chacha20poly1305::{
    XChaCha20Poly1305,
    aead::{Aead, AeadCore, KeyInit, OsRng, Payload},
};
use std::time::Duration;

/// Largest accepted [`AuthorizedPageBinding`], in bytes.
pub const AUTHORIZED_PAGE_MAX_BINDING_BYTES: usize = 4096;
/// Most components one [`AuthorizedPageBindingBuilder`] accepts.
pub const AUTHORIZED_PAGE_MAX_BINDING_COMPONENTS: usize = 32;
/// Most keys (the active key plus accept-only keys) in [`AuthorizedPageKeys`].
pub const AUTHORIZED_PAGE_MAX_KEYS: usize = 8;
/// Longest key identifier, in bytes.
pub const AUTHORIZED_PAGE_MAX_KEY_ID_BYTES: usize = 32;
/// Default cursor size bound, in bytes.
pub const AUTHORIZED_PAGE_DEFAULT_MAX_CURSOR_BYTES: usize = 8 * 1024;
/// Largest configurable cursor size bound, in bytes.
pub const AUTHORIZED_PAGE_CURSOR_BYTES_CEILING: usize = 64 * 1024;
/// Default page size bound, and the page size used when a request names none.
pub const AUTHORIZED_PAGE_DEFAULT_MAX_PAGE_SIZE: u32 = 100;
/// Default cursor lifetime.
pub const AUTHORIZED_PAGE_DEFAULT_CURSOR_TTL: Duration = Duration::from_secs(60 * 60);
/// Longest configurable cursor lifetime.
pub const AUTHORIZED_PAGE_CURSOR_TTL_CEILING: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// `reason` extension of the `CURSOR_INVALID` error for a cursor that
/// authenticated under the current binding and is past its lifetime.
pub const AUTHORIZED_PAGE_CURSOR_EXPIRED_REASON: &str = "AUTHORIZED_PAGE_CURSOR_EXPIRED";
/// `reason` extension of the `CURSOR_INVALID` error for a cursor that names a
/// key identifier this service no longer accepts (or never did).
pub const AUTHORIZED_PAGE_CURSOR_KEY_UNAVAILABLE_REASON: &str =
    "AUTHORIZED_PAGE_CURSOR_KEY_UNAVAILABLE";
/// `reason` extension of the `CURSOR_INVALID` error for an authenticated
/// clock-bound cursor whose pinned server clock is incompatible with the
/// current request's [`AuthorizedPageClock`] constraint.
pub const AUTHORIZED_PAGE_CURSOR_CLOCK_INCOMPATIBLE_REASON: &str =
    "AUTHORIZED_PAGE_CURSOR_CLOCK_INCOMPATIBLE";

/// Codec version 1 token prefix. A later codec gets a new prefix; a token
/// with any other prefix is refused, never reinterpreted.
const TOKEN_PREFIX: &str = "gomp1";
/// Codec version 2 token prefix for cursors that carry a server-pinned
/// [`PolicyClock`].
const TOKEN_PREFIX_V2: &str = "gomp2";
/// Domain separator authenticated with every version 1 token.
const AAD_DOMAIN: &[u8] = b"graphql-orm/authorized-page/v1";
/// Domain separator authenticated with every version 2 (clock-bound) token.
const AAD_DOMAIN_V2: &[u8] = b"graphql-orm/authorized-page/v2";
const NONCE_BYTES: usize = 24;
const TAG_BYTES: usize = 16;
const EXPIRY_BYTES: usize = 8;
const CLOCK_BYTES: usize = 12;
const V2_HEADER_BYTES: usize = CLOCK_BYTES * 2;

/// Why a context binding was refused. Carries no part of the binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AuthorizedPageBindingError {
    /// The binding, a component name or a component value is empty.
    Empty,
    /// The binding is longer than [`AUTHORIZED_PAGE_MAX_BINDING_BYTES`] or has
    /// more than [`AUTHORIZED_PAGE_MAX_BINDING_COMPONENTS`] components.
    TooLarge,
    /// A component name was used twice.
    DuplicateComponent,
}
impl std::fmt::Display for AuthorizedPageBindingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Empty => "authorized page binding has an empty part",
            Self::TooLarge => "authorized page binding is too large",
            Self::DuplicateComponent => "authorized page binding repeats a component",
        })
    }
}
impl std::error::Error for AuthorizedPageBindingError {}
impl AuthorizedPageBindingError {
    /// The sanitized public error for a resolver to return. A refused binding
    /// is a server defect, never client input, so this is
    /// `AUTHORIZATION_MISCONFIGURED` with its default message.
    pub fn into_graphql_error(self) -> async_graphql::Error {
        OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured).into_graphql_error()
    }
}

/// The server's statement of the context a page sequence belongs to.
///
/// The resolver builds it on **every** request from trusted server state only:
/// for example the committed snapshot generation, the source registration and
/// its incarnation, the workspace, the original and current principal and
/// their grants, and the credential, configuration and placement revisions.
/// Never build it from a GraphQL argument, a header the client controls, or
/// any other browser value. Leave nothing out that must end a page sequence
/// when it changes: the ORM cannot tell that a binding is incomplete.
///
/// The bytes are opaque to the ORM. They are authenticated with each
/// continuation and are never placed in it, so a client cannot read them, and
/// a continuation issued under different bytes is refused before any row is
/// read. `Debug` output is redacted.
#[derive(Clone, PartialEq, Eq)]
pub struct AuthorizedPageBinding(Vec<u8>);
impl AuthorizedPageBinding {
    /// Use bytes the server already has in a canonical form, such as a digest
    /// of its context stamps. One to [`AUTHORIZED_PAGE_MAX_BINDING_BYTES`] bytes.
    pub fn from_bytes(bytes: impl AsRef<[u8]>) -> Result<Self, AuthorizedPageBindingError> {
        let bytes = bytes.as_ref();
        if bytes.is_empty() {
            return Err(AuthorizedPageBindingError::Empty);
        }
        if bytes.len() > AUTHORIZED_PAGE_MAX_BINDING_BYTES {
            return Err(AuthorizedPageBindingError::TooLarge);
        }
        Ok(Self(bytes.to_vec()))
    }

    /// Compose a binding from named components without concatenation
    /// ambiguity.
    pub fn builder() -> AuthorizedPageBindingBuilder {
        AuthorizedPageBindingBuilder {
            names: Vec::new(),
            bytes: Vec::new(),
            error: None,
        }
    }

    pub(super) fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}
impl std::fmt::Debug for AuthorizedPageBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AuthorizedPageBinding([redacted])")
    }
}

/// Length-delimited composition of named binding components.
///
/// Components are bound in the order they are added, with their names, so the
/// resolver must add the same components in the same order on every request.
/// Empty names, empty values and repeated names are refused by
/// [`build`](Self::build): state an absent value explicitly (for example
/// `"none"`) rather than leaving it out.
#[derive(Clone)]
pub struct AuthorizedPageBindingBuilder {
    names: Vec<Vec<u8>>,
    bytes: Vec<u8>,
    error: Option<AuthorizedPageBindingError>,
}
impl AuthorizedPageBindingBuilder {
    /// Add one named component.
    pub fn component(mut self, name: &str, value: impl AsRef<[u8]>) -> Self {
        if self.error.is_some() {
            return self;
        }
        let value = value.as_ref();
        let name = name.as_bytes();
        self.error = if name.is_empty() || value.is_empty() {
            Some(AuthorizedPageBindingError::Empty)
        } else if self.names.iter().any(|known| known == name) {
            Some(AuthorizedPageBindingError::DuplicateComponent)
        } else if self.names.len() == AUTHORIZED_PAGE_MAX_BINDING_COMPONENTS
            || self.bytes.len() + 8 + name.len() + value.len() > AUTHORIZED_PAGE_MAX_BINDING_BYTES
        {
            Some(AuthorizedPageBindingError::TooLarge)
        } else {
            None
        };
        if self.error.is_none() {
            push_part(&mut self.bytes, name);
            push_part(&mut self.bytes, value);
            self.names.push(name.to_vec());
        }
        self
    }

    /// Finish the binding, or report the first refused component.
    pub fn build(self) -> Result<AuthorizedPageBinding, AuthorizedPageBindingError> {
        match self.error {
            Some(error) => Err(error),
            None => AuthorizedPageBinding::from_bytes(self.bytes),
        }
    }
}
impl std::fmt::Debug for AuthorizedPageBindingBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AuthorizedPageBindingBuilder([redacted])")
    }
}

/// Bounded parts only: every caller has already capped `part` far below `u32::MAX`.
fn push_part(bytes: &mut Vec<u8>, part: &[u8]) {
    bytes.extend_from_slice(&(part.len() as u32).to_be_bytes());
    bytes.extend_from_slice(part);
}

/// Why a key ring or page configuration was refused. Carries no key material.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AuthorizedPageConfigError {
    /// A key identifier is empty, longer than
    /// [`AUTHORIZED_PAGE_MAX_KEY_ID_BYTES`], or has a character other than
    /// ASCII letters, digits, `_` and `-`.
    InvalidKeyId,
    /// A key identifier was used twice.
    DuplicateKeyId,
    /// More than [`AUTHORIZED_PAGE_MAX_KEYS`] keys.
    TooManyKeys,
    /// A bound is zero, inconsistent or above its ceiling.
    InvalidBound,
}
impl std::fmt::Display for AuthorizedPageConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidKeyId => "invalid authorized page key identifier",
            Self::DuplicateKeyId => "duplicate authorized page key identifier",
            Self::TooManyKeys => "too many authorized page keys",
            Self::InvalidBound => "invalid authorized page bound",
        })
    }
}
impl std::error::Error for AuthorizedPageConfigError {}

fn valid_key_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= AUTHORIZED_PAGE_MAX_KEY_ID_BYTES
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The service-owned keys that seal and open page continuations.
///
/// Each key is a secret, randomly generated 32 bytes owned by the service and
/// held in its encrypted settings (or equivalent root-secret store), from
/// which the host loads it at start-up. Never derive a key from a provider
/// credential, a user or tenant secret, or any value a client can see or
/// choose, and never send one to a client. Every replica that serves the same
/// pages needs the same keys under the same identifiers.
///
/// A key identifier is a public, non-secret label that appears in each cursor.
///
/// # Rotation
///
/// 1. Add the new key with [`accepting`](Self::accepting) on every replica.
/// 2. Make it the active key (first argument of [`new`](Self::new)) and keep
///    the previous key with `accepting` for at least the cursor lifetime.
/// 3. Remove the previous key. Cursors sealed with it are then refused with
///    [`AUTHORIZED_PAGE_CURSOR_KEY_UNAVAILABLE_REASON`].
///
/// `Debug` output shows no key material.
#[derive(Clone)]
pub struct AuthorizedPageKeys {
    /// The active (sealing) key is first.
    keys: Vec<(String, [u8; 32])>,
}
impl AuthorizedPageKeys {
    /// A key ring whose only key seals new cursors and opens its own.
    pub fn new(
        active_key_id: impl Into<String>,
        active_key: [u8; 32],
    ) -> Result<Self, AuthorizedPageConfigError> {
        let id = active_key_id.into();
        if !valid_key_id(&id) {
            return Err(AuthorizedPageConfigError::InvalidKeyId);
        }
        Ok(Self {
            keys: vec![(id, active_key)],
        })
    }

    /// Also open cursors sealed with this key, without sealing new ones.
    pub fn accepting(
        mut self,
        key_id: impl Into<String>,
        key: [u8; 32],
    ) -> Result<Self, AuthorizedPageConfigError> {
        let id = key_id.into();
        if !valid_key_id(&id) {
            return Err(AuthorizedPageConfigError::InvalidKeyId);
        }
        if self.keys.iter().any(|(known, _)| *known == id) {
            return Err(AuthorizedPageConfigError::DuplicateKeyId);
        }
        if self.keys.len() == AUTHORIZED_PAGE_MAX_KEYS {
            return Err(AuthorizedPageConfigError::TooManyKeys);
        }
        self.keys.push((id, key));
        Ok(self)
    }
}
impl std::fmt::Debug for AuthorizedPageKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthorizedPageKeys")
            .field("keys", &self.keys.len())
            .finish_non_exhaustive()
    }
}

/// Server-owned keys and bounds for context-bound authorized pages.
///
/// `EntityQuery::fetch_authorized_page` fails closed until this is installed
/// with `Database::with_authorized_page_config`. It is independent of
/// `AuthorizedScanConfig`: installing one does not enable the other API.
#[derive(Clone, Debug)]
pub struct AuthorizedPageConfig {
    keys: AuthorizedPageKeys,
    batch_size: u32,
    max_scanned_rows: u32,
    max_page_size: u32,
    max_cursor_bytes: usize,
    cursor_ttl: Duration,
}
impl AuthorizedPageConfig {
    /// `batch_size` rows are fetched per statement and at most
    /// `max_scanned_rows` candidates are examined per request. Both must be
    /// non-zero and `batch_size` cannot exceed `max_scanned_rows`.
    pub fn new(
        keys: AuthorizedPageKeys,
        batch_size: u32,
        max_scanned_rows: u32,
    ) -> Result<Self, AuthorizedPageConfigError> {
        if batch_size == 0 || batch_size > max_scanned_rows {
            return Err(AuthorizedPageConfigError::InvalidBound);
        }
        Ok(Self {
            keys,
            batch_size,
            max_scanned_rows,
            max_page_size: AUTHORIZED_PAGE_DEFAULT_MAX_PAGE_SIZE,
            max_cursor_bytes: AUTHORIZED_PAGE_DEFAULT_MAX_CURSOR_BYTES,
            cursor_ttl: AUTHORIZED_PAGE_DEFAULT_CURSOR_TTL,
        })
    }

    /// Largest page a request may ask for; a larger `limit` is refused with
    /// `PAGE_LIMIT_EXCEEDED`, never truncated. A request without a limit gets
    /// the smaller of this and [`AUTHORIZED_PAGE_DEFAULT_MAX_PAGE_SIZE`].
    pub fn with_max_page_size(mut self, rows: u32) -> Result<Self, AuthorizedPageConfigError> {
        if rows == 0 {
            return Err(AuthorizedPageConfigError::InvalidBound);
        }
        self.max_page_size = rows;
        Ok(self)
    }

    /// Longest cursor accepted or issued, in bytes: 256 to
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

    /// How long a continuation stays usable after the page that issued it.
    /// Each page issues a fresh continuation, so this bounds the pause between
    /// two requests, not the whole traversal. At least one millisecond (the
    /// codec's resolution; a shorter lifetime is refused, not rounded), at most
    /// [`AUTHORIZED_PAGE_CURSOR_TTL_CEILING`]. Replicas compare it with their
    /// own clocks.
    pub fn with_cursor_ttl(mut self, ttl: Duration) -> Result<Self, AuthorizedPageConfigError> {
        if ttl.as_millis() == 0 || ttl > AUTHORIZED_PAGE_CURSOR_TTL_CEILING {
            return Err(AuthorizedPageConfigError::InvalidBound);
        }
        self.cursor_ttl = ttl;
        Ok(self)
    }

    /// Rows fetched per statement.
    pub fn batch_size(&self) -> u32 {
        self.batch_size
    }
    /// Candidates examined per request.
    pub fn max_scanned_rows(&self) -> u32 {
        self.max_scanned_rows
    }
    /// Largest page a request may ask for.
    pub fn max_page_size(&self) -> u32 {
        self.max_page_size
    }
    /// Longest cursor accepted or issued, in bytes.
    pub fn max_cursor_bytes(&self) -> usize {
        self.max_cursor_bytes
    }
    /// Lifetime of each continuation.
    pub fn cursor_ttl(&self) -> Duration {
        self.cursor_ttl
    }

    /// The page size for a request, or the public refusal.
    pub(super) fn resolve_limit(&self, limit: Option<i64>) -> async_graphql::Result<usize> {
        match limit {
            None => Ok(self
                .max_page_size
                .min(AUTHORIZED_PAGE_DEFAULT_MAX_PAGE_SIZE) as usize),
            Some(limit) if limit <= 0 => {
                Err(OrmPublicError::new(OrmErrorCode::InvalidInput).into_graphql_error())
            }
            Some(limit) if limit > i64::from(self.max_page_size) => {
                Err(OrmPublicError::new(OrmErrorCode::PageLimitExceeded).into_graphql_error())
            }
            Some(limit) => Ok(limit as usize),
        }
    }

    pub(super) fn seal(
        &self,
        binding: &AuthorizedPageBinding,
        entity: &str,
        fingerprint: &str,
        values: Vec<KeysetValue>,
    ) -> async_graphql::Result<String> {
        self.seal_at(binding, entity, fingerprint, values, now_ms())
    }

    pub(super) fn open(
        &self,
        binding: &AuthorizedPageBinding,
        entity: &str,
        fingerprint: &str,
        expected_values: usize,
        cursor: &str,
    ) -> async_graphql::Result<Vec<KeysetValue>> {
        self.open_at(
            binding,
            entity,
            fingerprint,
            expected_values,
            cursor,
            now_ms(),
        )
    }

    fn seal_at(
        &self,
        binding: &AuthorizedPageBinding,
        entity: &str,
        fingerprint: &str,
        values: Vec<KeysetValue>,
        now_ms: u64,
    ) -> async_graphql::Result<String> {
        seal_token_at(
            &self.keys,
            TOKEN_PREFIX,
            AAD_DOMAIN,
            self.max_cursor_bytes,
            self.cursor_ttl,
            binding,
            entity,
            fingerprint,
            values,
            now_ms,
        )
    }

    fn open_at(
        &self,
        binding: &AuthorizedPageBinding,
        entity: &str,
        fingerprint: &str,
        expected_values: usize,
        cursor: &str,
        now_ms: u64,
    ) -> async_graphql::Result<Vec<KeysetValue>> {
        open_token_at(
            &self.keys,
            TOKEN_PREFIX,
            AAD_DOMAIN,
            self.max_cursor_bytes,
            binding,
            entity,
            fingerprint,
            expected_values,
            cursor,
            now_ms,
        )
        .map_err(|error| match error {
            OpenTokenError::Invalid => {
                OrmPublicError::new(OrmErrorCode::CursorInvalid).into_graphql_error()
            }
            OpenTokenError::KeyUnavailable => {
                invalid_with_reason(AUTHORIZED_PAGE_CURSOR_KEY_UNAVAILABLE_REASON)
            }
            OpenTokenError::Expired => invalid_with_reason(AUTHORIZED_PAGE_CURSOR_EXPIRED_REASON),
        })
    }

    pub(super) fn seal_with_clock(
        &self,
        binding: &AuthorizedPageBinding,
        entity: &str,
        fingerprint: &str,
        values: Vec<KeysetValue>,
        pinned_clock: PolicyClock,
        issued_at: PolicyClock,
    ) -> async_graphql::Result<String> {
        let unavailable =
            || OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured).into_graphql_error();
        let (key_id, key) = &self.keys.keys[0];
        let mut plaintext = Vec::with_capacity(V2_HEADER_BYTES + 128);
        plaintext.extend_from_slice(&issued_at.unix_seconds().to_be_bytes());
        plaintext.extend_from_slice(&issued_at.subsec_micros().to_be_bytes());
        plaintext.extend_from_slice(&pinned_clock.unix_seconds().to_be_bytes());
        plaintext.extend_from_slice(&pinned_clock.subsec_micros().to_be_bytes());
        plaintext.extend_from_slice(encode_keyset_cursor(fingerprint, values).as_bytes());
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        let ciphertext = XChaCha20Poly1305::new(key.into())
            .encrypt(
                &nonce,
                Payload {
                    msg: &plaintext,
                    aad: &associated_data_for(AAD_DOMAIN_V2, key_id, entity, fingerprint, binding),
                },
            )
            .map_err(|_| unavailable())?;
        let mut sealed = nonce.to_vec();
        sealed.extend_from_slice(&ciphertext);
        let token = format!(
            "{TOKEN_PREFIX_V2}.{key_id}.{}",
            URL_SAFE_NO_PAD.encode(sealed)
        );
        if token.len() > self.max_cursor_bytes {
            return Err(unavailable());
        }
        Ok(token)
    }

    pub(super) fn open_with_clock(
        &self,
        binding: &AuthorizedPageBinding,
        entity: &str,
        fingerprint: &str,
        expected_values: usize,
        cursor: &str,
        clock_mode: AuthorizedPageClock,
    ) -> async_graphql::Result<(Vec<KeysetValue>, CursorPolicyClock)> {
        let invalid = || OrmPublicError::new(OrmErrorCode::CursorInvalid).into_graphql_error();
        if cursor.len() > self.max_cursor_bytes {
            return Err(invalid());
        }
        let mut pieces = cursor.split('.');
        let (Some(TOKEN_PREFIX_V2), Some(key_id), Some(encoded), None) =
            (pieces.next(), pieces.next(), pieces.next(), pieces.next())
        else {
            return Err(invalid());
        };
        if !valid_key_id(key_id) {
            return Err(invalid());
        }
        let sealed = URL_SAFE_NO_PAD.decode(encoded).map_err(|_| invalid())?;
        if sealed.len() < NONCE_BYTES + TAG_BYTES + V2_HEADER_BYTES {
            return Err(invalid());
        }
        let Some((_, key)) = self.keys.keys.iter().find(|(known, _)| known == key_id) else {
            return Err(invalid_with_reason(
                AUTHORIZED_PAGE_CURSOR_KEY_UNAVAILABLE_REASON,
            ));
        };
        let (nonce, ciphertext) = sealed.split_at(NONCE_BYTES);
        let plaintext = XChaCha20Poly1305::new(key.into())
            .decrypt(
                nonce.into(),
                Payload {
                    msg: ciphertext,
                    aad: &associated_data_for(AAD_DOMAIN_V2, key_id, entity, fingerprint, binding),
                },
            )
            .map_err(|_| invalid())?;
        let (header, position) = plaintext
            .split_at_checked(V2_HEADER_BYTES)
            .ok_or_else(invalid)?;
        let issued_at = decode_clock(&header[..CLOCK_BYTES]).ok_or_else(invalid)?;
        let pinned_clock = decode_clock(&header[CLOCK_BYTES..]).ok_or_else(invalid)?;

        let now = clock_mode.now();
        let Some(since_issued) = now.duration_since(issued_at) else {
            return Err(invalid_with_reason(
                AUTHORIZED_PAGE_CURSOR_CLOCK_INCOMPATIBLE_REASON,
            ));
        };
        if since_issued >= self.cursor_ttl {
            return Err(invalid_with_reason(AUTHORIZED_PAGE_CURSOR_EXPIRED_REASON));
        }
        match clock_mode {
            AuthorizedPageClock::Pinned { .. } => {
                let Some(since_pinned) = now.duration_since(pinned_clock) else {
                    return Err(invalid_with_reason(
                        AUTHORIZED_PAGE_CURSOR_CLOCK_INCOMPATIBLE_REASON,
                    ));
                };
                if since_pinned >= self.cursor_ttl {
                    return Err(invalid_with_reason(AUTHORIZED_PAGE_CURSOR_EXPIRED_REASON));
                }
            }
            AuthorizedPageClock::Exact { .. } => {
                if pinned_clock != now {
                    return Err(invalid_with_reason(
                        AUTHORIZED_PAGE_CURSOR_CLOCK_INCOMPATIBLE_REASON,
                    ));
                }
            }
        }
        let position = std::str::from_utf8(position).map_err(|_| invalid())?;
        let values = decode_keyset_cursor(position, fingerprint, expected_values)
            .map_err(|error| error.into_graphql_error())?;
        Ok((
            values,
            CursorPolicyClock::from_cursor(pinned_clock, now, issued_at),
        ))
    }
}

/// Refusal category returned by the shared sealed cursor codec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OpenTokenError {
    Invalid,
    KeyUnavailable,
    Expired,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn seal_token_at(
    keys: &AuthorizedPageKeys,
    prefix: &str,
    aad_domain: &[u8],
    max_cursor_bytes: usize,
    cursor_ttl: Duration,
    binding: &AuthorizedPageBinding,
    entity: &str,
    fingerprint: &str,
    values: Vec<KeysetValue>,
    now_ms: u64,
) -> async_graphql::Result<String> {
    // A position that cannot be sealed within the bounds is a server-side
    // limit, reported without the position.
    let unavailable =
        || OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured).into_graphql_error();
    let (key_id, key) = &keys.keys[0];
    let ttl_ms = u64::try_from(cursor_ttl.as_millis()).map_err(|_| unavailable())?;
    let expires_at = now_ms.checked_add(ttl_ms).ok_or_else(unavailable)?;
    let mut plaintext = expires_at.to_be_bytes().to_vec();
    plaintext.extend_from_slice(encode_keyset_cursor(fingerprint, values).as_bytes());
    let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
    let ciphertext = XChaCha20Poly1305::new(key.into())
        .encrypt(
            &nonce,
            Payload {
                msg: &plaintext,
                aad: &associated_data_for(aad_domain, key_id, entity, fingerprint, binding),
            },
        )
        .map_err(|_| unavailable())?;
    let mut sealed = nonce.to_vec();
    sealed.extend_from_slice(&ciphertext);
    let token = format!("{prefix}.{key_id}.{}", URL_SAFE_NO_PAD.encode(sealed));
    if token.len() > max_cursor_bytes {
        return Err(unavailable());
    }
    Ok(token)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn open_token_at(
    keys: &AuthorizedPageKeys,
    prefix: &str,
    aad_domain: &[u8],
    max_cursor_bytes: usize,
    binding: &AuthorizedPageBinding,
    entity: &str,
    fingerprint: &str,
    expected_values: usize,
    cursor: &str,
    now_ms: u64,
) -> Result<Vec<KeysetValue>, OpenTokenError> {
    // Size is checked before any parsing or decoding work.
    if cursor.len() > max_cursor_bytes {
        return Err(OpenTokenError::Invalid);
    }
    let mut pieces = cursor.split('.');
    let (Some(token_prefix), Some(key_id), Some(encoded), None) =
        (pieces.next(), pieces.next(), pieces.next(), pieces.next())
    else {
        return Err(OpenTokenError::Invalid);
    };
    if token_prefix != prefix || !valid_key_id(key_id) {
        return Err(OpenTokenError::Invalid);
    }
    let sealed = URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|_| OpenTokenError::Invalid)?;
    if sealed.len() < NONCE_BYTES + TAG_BYTES + EXPIRY_BYTES {
        return Err(OpenTokenError::Invalid);
    }
    let Some((_, key)) = keys.keys.iter().find(|(known, _)| known == key_id) else {
        return Err(OpenTokenError::KeyUnavailable);
    };
    let (nonce, ciphertext) = sealed.split_at(NONCE_BYTES);
    // Tampering, truncation, a wrong key and a changed binding, entity,
    // order or filter all fail here, indistinguishably, before the position is read.
    let plaintext = XChaCha20Poly1305::new(key.into())
        .decrypt(
            nonce.into(),
            Payload {
                msg: ciphertext,
                aad: &associated_data_for(aad_domain, key_id, entity, fingerprint, binding),
            },
        )
        .map_err(|_| OpenTokenError::Invalid)?;
    let (expiry, position) = plaintext
        .split_at_checked(EXPIRY_BYTES)
        .ok_or(OpenTokenError::Invalid)?;
    let expires_at = u64::from_be_bytes(expiry.try_into().map_err(|_| OpenTokenError::Invalid)?);
    if now_ms >= expires_at {
        return Err(OpenTokenError::Expired);
    }
    let position = std::str::from_utf8(position).map_err(|_| OpenTokenError::Invalid)?;
    decode_keyset_cursor(position, fingerprint, expected_values)
        .map_err(|_| OpenTokenError::Invalid)
}

fn decode_clock(bytes: &[u8]) -> Option<PolicyClock> {
    let seconds = i64::from_be_bytes(bytes.get(..8)?.try_into().ok()?);
    let micros = u32::from_be_bytes(bytes.get(8..12)?.try_into().ok()?);
    PolicyClock::from_parts(seconds, micros).ok()
}

fn invalid_with_reason(reason: &'static str) -> async_graphql::Error {
    use async_graphql::ErrorExtensions;
    OrmPublicError::new(OrmErrorCode::CursorInvalid)
        .into_graphql_error()
        .extend_with(|_, extensions| extensions.set("reason", reason))
}

/// Everything a cursor is bound to. A cursor reaches the expiry check only
/// when all of it matches, so a mismatch never reveals that a cursor expired.
fn associated_data_for(
    domain: &[u8],
    key_id: &str,
    entity: &str,
    fingerprint: &str,
    binding: &AuthorizedPageBinding,
) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(
        domain.len() + key_id.len() + entity.len() + fingerprint.len() + binding.0.len() + 20,
    );
    for part in [
        domain,
        key_id.as_bytes(),
        entity.as_bytes(),
        fingerprint.as_bytes(),
        binding.0.as_slice(),
    ] {
        push_part(&mut bytes, part);
    }
    bytes
}

pub(super) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok())
        // A clock before the epoch cannot establish that a cursor is live.
        .unwrap_or(u64::MAX)
}

/// How a context-bound authorized page binds and verifies its server
/// [`PolicyClock`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthorizedPageClock {
    /// Seal `now` into the cursor on page 1 and evaluate continuations at that
    /// verified pinned clock while it stays within `cursor_ttl` and not ahead
    /// of `now`.
    Pinned {
        /// Current server wall clock for this request.
        now: PolicyClock,
    },
    /// Seal `now` into the cursor on page 1 and refuse any continuation whose
    /// pinned clock does not equal `now`.
    Exact {
        /// Current server wall clock for this request.
        now: PolicyClock,
    },
}

impl AuthorizedPageClock {
    /// Current request server clock supplied by the host.
    pub const fn now(self) -> PolicyClock {
        match self {
            Self::Pinned { now } | Self::Exact { now } => now,
        }
    }
}

/// Authenticated, cursor-bound [`PolicyClock`] context delivered to
/// [`RowPolicy`](super::RowPolicy) callbacks during a clock-pinned or
/// exact-clock authorized page
/// ([`EntityQuery::fetch_authorized_page_with_clock`](super::EntityQuery::fetch_authorized_page_with_clock)
/// or [`EntityQuery::fetch_authorized_page`](super::EntityQuery::fetch_authorized_page)
/// configured with [`AuthorizedPageRequest::with_pinned_clock`] or
/// [`AuthorizedPageRequest::with_exact_clock`]).
///
/// Hosts cannot construct this type from client input: the ORM builds it only
/// from the host's trusted [`AuthorizedPageClock`] on page 1, or after
/// authenticating a `gomp2` continuation cursor against
/// [`AuthorizedPageBinding`], the configured [`AuthorizedPageKeys`], entity
/// name, keyset order and filter fingerprint, and
/// [`AuthorizedPageConfig::cursor_ttl`].
///
/// Current entity, row, and field authorization is still re-evaluated fresh on
/// every page: a pinned cutoff clock freezes the time window, never the
/// caller's authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CursorPolicyClock {
    effective_clock: PolicyClock,
    request_clock: PolicyClock,
    issued_at: PolicyClock,
    continuation: bool,
}

impl CursorPolicyClock {
    pub(super) const fn from_first_page(request_clock: PolicyClock) -> Self {
        Self {
            effective_clock: request_clock,
            request_clock,
            issued_at: request_clock,
            continuation: false,
        }
    }

    pub(super) const fn from_cursor(
        effective_clock: PolicyClock,
        request_clock: PolicyClock,
        issued_at: PolicyClock,
    ) -> Self {
        Self {
            effective_clock,
            request_clock,
            issued_at,
            continuation: true,
        }
    }

    /// The verified cutoff [`PolicyClock`] under which this page evaluates row
    /// visibility, residual row callbacks, derived scalar filters, and keyset
    /// bounds.
    ///
    /// On page 1 this equals [`Self::request_clock`]. On a continuation page
    /// this is the authenticated pinned clock carried inside the `gomp2`
    /// cursor.
    pub const fn effective_clock(self) -> PolicyClock {
        self.effective_clock
    }

    /// The current server [`PolicyClock`] supplied by the host for this
    /// request (used to enforce [`AuthorizedPageConfig::cursor_ttl`] and
    /// [`AuthorizedPageClock`] bounds).
    pub const fn request_clock(self) -> PolicyClock {
        self.request_clock
    }

    /// The server [`PolicyClock`] at which the incoming continuation cursor
    /// was sealed (or [`Self::request_clock`] on page 1).
    pub const fn issued_at(self) -> PolicyClock {
        self.issued_at
    }

    /// `false` on the first page (no cursor), `true` on an authenticated
    /// `gomp2` continuation page.
    pub const fn is_continuation(self) -> bool {
        self.continuation
    }

    /// Elapsed server duration between [`Self::effective_clock`] and
    /// [`Self::request_clock`]. Always [`Duration::ZERO`] on page 1 and in
    /// [`AuthorizedPageClock::Exact`] mode.
    pub fn elapsed_since_pinned(self) -> Duration {
        self.request_clock
            .duration_since(self.effective_clock)
            .unwrap_or(Duration::ZERO)
    }
}

/// One request for a context-bound authorized page.
///
/// `binding` comes from the server on every request. `after` and `limit` may
/// come from the client: `after` is the previous page's
/// `page_info.continuation`, verbatim.
#[derive(Clone, Debug)]
pub struct AuthorizedPageRequest {
    pub(super) binding: AuthorizedPageBinding,
    pub(super) after: Option<String>,
    pub(super) limit: Option<i64>,
    pub(super) clock: Option<AuthorizedPageClock>,
}
impl AuthorizedPageRequest {
    /// The first page under `binding`, with the default page size.
    pub fn new(binding: AuthorizedPageBinding) -> Self {
        Self {
            binding,
            after: None,
            limit: None,
            clock: None,
        }
    }
    /// Continue after a continuation issued under the same binding.
    pub fn after(mut self, continuation: Option<String>) -> Self {
        self.after = continuation;
        self
    }
    /// Ask for at most this many visible rows.
    pub fn limit(mut self, limit: Option<i64>) -> Self {
        self.limit = limit;
        self
    }
    /// Pin the server's [`PolicyClock`] into the signed cursor on page 1 and
    /// reuse that verified clock across continuations within `cursor_ttl`.
    pub fn with_pinned_clock(mut self, now: PolicyClock) -> Self {
        self.clock = Some(AuthorizedPageClock::Pinned { now });
        self
    }
    /// Pin the server's [`PolicyClock`] into the signed cursor on page 1 and
    /// refuse continuations if the server clock no longer matches it.
    pub fn with_exact_clock(mut self, now: PolicyClock) -> Self {
        self.clock = Some(AuthorizedPageClock::Exact { now });
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTITY: &str = "Record";
    const ORDER: &str = "page:Record:rank asc, id asc";

    fn config(id: &str, key: u8) -> AuthorizedPageConfig {
        AuthorizedPageConfig::new(AuthorizedPageKeys::new(id, [key; 32]).unwrap(), 4, 16).unwrap()
    }
    fn binding(generation: &str) -> AuthorizedPageBinding {
        AuthorizedPageBinding::builder()
            .component("snapshot", generation)
            .component("workspace", "w1")
            .build()
            .unwrap()
    }
    fn position() -> Vec<KeysetValue> {
        vec![KeysetValue::Int(7), KeysetValue::String("secret-id".into())]
    }
    fn extension(error: &async_graphql::Error, name: &str) -> Option<String> {
        match error.extensions.as_ref()?.get(name)? {
            async_graphql::Value::String(value) => Some(value.clone()),
            _ => None,
        }
    }
    fn refused(result: async_graphql::Result<Vec<KeysetValue>>) -> Option<String> {
        let error = result.unwrap_err();
        assert_eq!(extension(&error, "code").as_deref(), Some("CURSOR_INVALID"));
        assert_eq!(error.message, "invalid cursor");
        extension(&error, "reason")
    }

    #[test]
    fn round_trips_and_is_bound_to_binding_entity_and_order() {
        let config = config("k1", 1);
        let token = config
            .seal_at(&binding("g1"), ENTITY, ORDER, position(), 1_000)
            .unwrap();
        let open = |binding: &AuthorizedPageBinding, entity, order| {
            config.open_at(binding, entity, order, 2, &token, 2_000)
        };
        assert_eq!(open(&binding("g1"), ENTITY, ORDER).unwrap(), position());
        assert_eq!(refused(open(&binding("g2"), ENTITY, ORDER)), None);
        assert_eq!(refused(open(&binding("g1"), "Other", ORDER)), None);
        assert_eq!(refused(open(&binding("g1"), ENTITY, "page:Record:x")), None);
        // Neither the position nor the binding is readable in the token.
        let body = URL_SAFE_NO_PAD
            .decode(token.rsplit('.').next().unwrap())
            .unwrap();
        // Long needles only: a short one can occur in random bytes by chance.
        for needle in [
            b"secret-id".as_slice(),
            b"snapshot",
            b"workspace",
            b"page:Record",
        ] {
            assert!(!body.windows(needle.len()).any(|window| window == needle));
            assert!(!token.contains(std::str::from_utf8(needle).unwrap()));
        }
        // Each token is sealed under a fresh nonce.
        let again = config
            .seal_at(&binding("g1"), ENTITY, ORDER, position(), 1_000)
            .unwrap();
        assert_ne!(token, again);
    }

    #[test]
    fn expiry_is_exact_and_reported_only_after_authentication() {
        let config = config("k1", 1)
            .with_cursor_ttl(Duration::from_millis(500))
            .unwrap();
        let token = config
            .seal_at(&binding("g1"), ENTITY, ORDER, position(), 1_000)
            .unwrap();
        let open = |binding: &AuthorizedPageBinding, now| {
            config.open_at(binding, ENTITY, ORDER, 2, &token, now)
        };
        assert!(open(&binding("g1"), 1_499).is_ok());
        for now in [1_500, 9_999, u64::MAX] {
            assert_eq!(
                refused(open(&binding("g1"), now)).as_deref(),
                Some(AUTHORIZED_PAGE_CURSOR_EXPIRED_REASON)
            );
        }
        // A wrong binding does not learn that the cursor has expired.
        assert_eq!(refused(open(&binding("g2"), 9_999)), None);
        // Nor does a replay under another entity, order or filter: only a
        // fully authentic cursor reaches the expiry check.
        for (entity, order) in [
            ("Other", ORDER),
            (ENTITY, "page:Record:rank desc, id asc"),
            (ENTITY, "page:Record:rank asc, id asc:filter-v1:00"),
        ] {
            let replay = config.open_at(&binding("g1"), entity, order, 2, &token, 9_999);
            assert_eq!(refused(replay), None);
        }
    }

    #[test]
    fn rotation_accepts_retained_keys_and_refuses_removed_and_wrong_keys() {
        let old = config("k1", 1);
        let token = old
            .seal_at(&binding("g1"), ENTITY, ORDER, position(), 0)
            .unwrap();
        let rotated = AuthorizedPageConfig::new(
            AuthorizedPageKeys::new("k2", [2; 32])
                .unwrap()
                .accepting("k1", [1; 32])
                .unwrap(),
            4,
            16,
        )
        .unwrap();
        let open = |config: &AuthorizedPageConfig, token: &str| {
            config.open_at(&binding("g1"), ENTITY, ORDER, 2, token, 1)
        };
        assert_eq!(open(&rotated, &token).unwrap(), position());
        let fresh = rotated
            .seal_at(&binding("g1"), ENTITY, ORDER, position(), 0)
            .unwrap();
        assert!(fresh.starts_with("gomp1.k2."));
        // A replica that has not yet learned the new key refuses its cursors.
        assert_eq!(
            refused(open(&old, &fresh)).as_deref(),
            Some(AUTHORIZED_PAGE_CURSOR_KEY_UNAVAILABLE_REASON)
        );
        assert_eq!(
            refused(open(&config("k2", 2), &token)).as_deref(),
            Some(AUTHORIZED_PAGE_CURSOR_KEY_UNAVAILABLE_REASON)
        );
        // The same identifier over different key bytes fails authentication.
        assert_eq!(refused(open(&config("k1", 9), &token)), None);
        // Relabelling a token does not move it to another key.
        let relabelled = token.replacen("gomp1.k1.", "gomp1.k2.", 1);
        assert_eq!(refused(open(&rotated, &relabelled)), None);
    }

    #[test]
    fn malformed_tampered_truncated_and_oversized_tokens_are_refused() {
        let config = config("k1", 1);
        let token = config
            .seal_at(&binding("g1"), ENTITY, ORDER, position(), 0)
            .unwrap();
        let open = |token: &str| config.open_at(&binding("g1"), ENTITY, ORDER, 2, token, 1);
        assert!(open(&token).is_ok());
        let body_start = token.rfind('.').unwrap() + 1;
        // Every single-character change to the sealed body is refused.
        for index in body_start..token.len() {
            let mut bytes = token.clone().into_bytes();
            bytes[index] = if bytes[index] == b'A' { b'B' } else { b'A' };
            assert_eq!(refused(open(std::str::from_utf8(&bytes).unwrap())), None);
        }
        for length in 0..token.len() {
            assert_eq!(refused(open(&token[..length])), None);
        }
        for malformed in [
            String::new(),
            "gomp1".into(),
            "gomp1..".into(),
            format!("gomp2{}", &token[5..]),
            format!("goms1{}", &token[5..]),
            format!("goms2{}", &token[5..]),
            format!("{token}.x"),
            format!("{token}="),
            token.replacen("gomp1.k1.", "gomp1.k 1.", 1),
            format!("gomp1.{}.{}", "k".repeat(33), &token[body_start..]),
            format!(
                "{token}{}",
                "A".repeat(AUTHORIZED_PAGE_DEFAULT_MAX_CURSOR_BYTES)
            ),
        ] {
            assert_eq!(refused(open(&malformed)), None);
        }
        // A position that does not fit the bound is never issued.
        let tight = config.clone().with_max_cursor_bytes(256).unwrap();
        let large = vec![KeysetValue::String("x".repeat(512)), KeysetValue::Int(1)];
        assert!(
            tight
                .seal_at(&binding("g1"), ENTITY, ORDER, large, 0)
                .is_err()
        );
    }

    #[test]
    fn bindings_keys_and_bounds_are_validated_without_echoing_values() {
        use AuthorizedPageBindingError as B;
        use AuthorizedPageConfigError as C;
        assert_eq!(AuthorizedPageBinding::from_bytes([]).unwrap_err(), B::Empty);
        assert!(AuthorizedPageBinding::from_bytes([1; AUTHORIZED_PAGE_MAX_BINDING_BYTES]).is_ok());
        assert_eq!(
            AuthorizedPageBinding::from_bytes([1; AUTHORIZED_PAGE_MAX_BINDING_BYTES + 1])
                .unwrap_err(),
            B::TooLarge
        );
        let builder = AuthorizedPageBinding::builder;
        assert_eq!(builder().build().unwrap_err(), B::Empty);
        assert_eq!(builder().component("", "v").build().unwrap_err(), B::Empty);
        assert_eq!(builder().component("n", "").build().unwrap_err(), B::Empty);
        assert_eq!(
            builder()
                .component("n", "a")
                .component("n", "b")
                .build()
                .unwrap_err(),
            B::DuplicateComponent
        );
        assert_eq!(
            builder()
                .component("n", [0; AUTHORIZED_PAGE_MAX_BINDING_BYTES])
                .build()
                .unwrap_err(),
            B::TooLarge
        );
        let mut many = builder();
        for index in 0..=AUTHORIZED_PAGE_MAX_BINDING_COMPONENTS {
            many = many.component(&format!("c{index}"), "v");
        }
        assert_eq!(many.build().unwrap_err(), B::TooLarge);
        // Components cannot be shifted between names and values.
        let pair = |a: &str, b: &str| builder().component(a, b).build().unwrap();
        assert_ne!(pair("ab", "c"), pair("a", "bc"));
        assert_ne!(
            builder()
                .component("a", "1")
                .component("b", "2")
                .build()
                .unwrap(),
            builder()
                .component("b", "2")
                .component("a", "1")
                .build()
                .unwrap()
        );
        let secret = binding("generation-secret");
        assert!(!format!("{secret:?}").contains("generation-secret"));

        for id in ["", "has space", "dot.ted", &"k".repeat(33)] {
            assert_eq!(
                AuthorizedPageKeys::new(id, [1; 32]).unwrap_err(),
                C::InvalidKeyId
            );
        }
        let keys = AuthorizedPageKeys::new("k0", [0xAB; 32]).unwrap();
        assert_eq!(
            keys.clone().accepting("k0", [2; 32]).unwrap_err(),
            C::DuplicateKeyId
        );
        let mut full = keys.clone();
        for index in 1..AUTHORIZED_PAGE_MAX_KEYS {
            full = full
                .accepting(format!("k{index}"), [index as u8; 32])
                .unwrap();
        }
        assert_eq!(
            full.accepting("extra", [9; 32]).unwrap_err(),
            C::TooManyKeys
        );
        let new = |batch, budget| AuthorizedPageConfig::new(keys.clone(), batch, budget);
        assert_eq!(new(0, 4).unwrap_err(), C::InvalidBound);
        assert_eq!(new(5, 4).unwrap_err(), C::InvalidBound);
        let config = new(4, 4).unwrap();
        let debug = format!("{config:?}");
        assert!(!debug.contains("171") && !debug.to_lowercase().contains("ab, ab"));
        assert!(config.clone().with_max_page_size(0).is_err());
        assert!(config.clone().with_max_cursor_bytes(255).is_err());
        assert!(
            config
                .clone()
                .with_max_cursor_bytes(AUTHORIZED_PAGE_CURSOR_BYTES_CEILING + 1)
                .is_err()
        );
        // A lifetime below the codec's millisecond resolution is refused
        // rather than truncated to an immediately expired cursor.
        for ttl in [
            Duration::ZERO,
            Duration::from_nanos(1),
            Duration::from_micros(999),
        ] {
            assert_eq!(
                config.clone().with_cursor_ttl(ttl).unwrap_err(),
                C::InvalidBound
            );
        }
        assert!(
            config
                .clone()
                .with_cursor_ttl(Duration::from_millis(1))
                .is_ok()
        );
        assert!(
            config
                .clone()
                .with_cursor_ttl(AUTHORIZED_PAGE_CURSOR_TTL_CEILING + Duration::from_secs(1))
                .is_err()
        );
        let config = config.with_max_page_size(3).unwrap();
        assert_eq!(config.resolve_limit(None).unwrap(), 3);
        assert_eq!(config.resolve_limit(Some(3)).unwrap(), 3);
        let code = |limit| extension(&config.resolve_limit(Some(limit)).unwrap_err(), "code");
        assert_eq!(code(4).as_deref(), Some("PAGE_LIMIT_EXCEEDED"));
        assert_eq!(code(0).as_deref(), Some("INVALID_INPUT"));
        assert_eq!(code(-1).as_deref(), Some("INVALID_INPUT"));
    }

    #[test]
    fn clock_bound_v2_cursors_pin_clock_enforce_ttl_and_refuse_incompatible_bounds() {
        let config = config("k1", 1)
            .with_cursor_ttl(Duration::from_secs(60))
            .unwrap();
        let t1 = PolicyClock::from_unix_seconds(1_700_000_000).unwrap();
        let t_within = PolicyClock::from_unix_seconds(1_700_000_030).unwrap();
        let t_expired = PolicyClock::from_unix_seconds(1_700_000_060).unwrap();
        let t_before = PolicyClock::from_unix_seconds(1_699_999_999).unwrap();

        let token = config
            .seal_with_clock(&binding("g1"), ENTITY, ORDER, position(), t1, t1)
            .unwrap();
        assert!(token.starts_with("gomp2.k1."));

        // V1 and V2 tokens are never interchangeable.
        let v1 = config
            .seal_at(&binding("g1"), ENTITY, ORDER, position(), 1_000)
            .unwrap();
        assert_eq!(
            refused(config.open_at(&binding("g1"), ENTITY, ORDER, 2, &token, 2_000)),
            None
        );
        assert!(
            config
                .open_with_clock(
                    &binding("g1"),
                    ENTITY,
                    ORDER,
                    2,
                    &v1,
                    AuthorizedPageClock::Pinned { now: t1 },
                )
                .is_err()
        );

        // Pinned mode recovers T1 while within TTL.
        let (values, pinned) = config
            .open_with_clock(
                &binding("g1"),
                ENTITY,
                ORDER,
                2,
                &token,
                AuthorizedPageClock::Pinned { now: t_within },
            )
            .unwrap();
        assert_eq!(values, position());
        assert_eq!(pinned.effective_clock(), t1);
        assert_eq!(pinned.request_clock(), t_within);
        assert_eq!(pinned.issued_at(), t1);
        assert!(pinned.is_continuation());
        assert_eq!(pinned.elapsed_since_pinned(), Duration::from_secs(30));

        // Pinned mode refuses expired cursor and earlier clock.
        let expired_err = config
            .open_with_clock(
                &binding("g1"),
                ENTITY,
                ORDER,
                2,
                &token,
                AuthorizedPageClock::Pinned { now: t_expired },
            )
            .unwrap_err();
        assert_eq!(
            extension(&expired_err, "reason").as_deref(),
            Some(AUTHORIZED_PAGE_CURSOR_EXPIRED_REASON)
        );
        let backward_err = config
            .open_with_clock(
                &binding("g1"),
                ENTITY,
                ORDER,
                2,
                &token,
                AuthorizedPageClock::Pinned { now: t_before },
            )
            .unwrap_err();
        assert_eq!(
            extension(&backward_err, "reason").as_deref(),
            Some(AUTHORIZED_PAGE_CURSOR_CLOCK_INCOMPATIBLE_REASON)
        );

        // Exact mode accepts T1 and refuses shifted T_within.
        assert!(
            config
                .open_with_clock(
                    &binding("g1"),
                    ENTITY,
                    ORDER,
                    2,
                    &token,
                    AuthorizedPageClock::Exact { now: t1 },
                )
                .is_ok()
        );
        let mismatch_err = config
            .open_with_clock(
                &binding("g1"),
                ENTITY,
                ORDER,
                2,
                &token,
                AuthorizedPageClock::Exact { now: t_within },
            )
            .unwrap_err();
        assert_eq!(
            extension(&mismatch_err, "reason").as_deref(),
            Some(AUTHORIZED_PAGE_CURSOR_CLOCK_INCOMPATIBLE_REASON)
        );

        // Cross-binding replay fails authentication indistinguishably (no reason).
        let replay_err = config
            .open_with_clock(
                &binding("g2"),
                ENTITY,
                ORDER,
                2,
                &token,
                AuthorizedPageClock::Pinned { now: t_expired },
            )
            .unwrap_err();
        assert_eq!(extension(&replay_err, "reason"), None);
    }
}
