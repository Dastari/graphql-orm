use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    net::IpAddr,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[cfg(feature = "auth-agql")]
use std::sync::atomic::AtomicU64;

use arc_swap::ArcSwapOption;
use base64::Engine as _;
use sha2::{Digest as _, Sha256};

#[cfg(feature = "auth-agql")]
use agql_auth::{
    AccessTokenKeyResolver, AuthError, AuthResult, JwsAlgorithm as AgqlJwsAlgorithm, ResolvedKey,
    RoleScopeCatalogueValidationOptions, RoleScopeExpansionError, RoleScopeExpansionProvider,
    SignedRoleScopeCatalogue, StaticRoleScopeExpansion, VerificationKey, effective_scopes,
};
use futures::future::BoxFuture;
use jsonwebtoken::{
    Algorithm, DecodingKey, Validation, decode,
    jwk::{AlgorithmParameters, EllipticCurve, Jwk, KeyAlgorithm},
};
#[cfg(feature = "pqc")]
use ml_dsa::{
    EncodedVerifyingKey, MlDsa44, MlDsa65, MlDsa87, MlDsaParams, Signature as MlDsaSignature,
    VerifyingKey as MlDsaKey,
};
use reqwest::{
    Client,
    header::{HeaderMap, HeaderName, HeaderValue},
    redirect::Policy,
};
use serde::Deserialize;
use serde_json::Value as JsonValue;
use url::Url;

use crate::{
    AuthenticatedPrincipal, AuthenticationError, AuthenticationProvider, RouterError,
    RouterErrorKind,
    http_body::{FetchError, USER_AGENT, fetch_bounded},
};

const DEFAULT_CACHE_TTL: Duration = Duration::from_secs(15 * 60);
const DEFAULT_REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_MAX_JWKS_BYTES: usize = 1024 * 1024;
const DEFAULT_UNKNOWN_KEY_REFRESH_COOLDOWN: Duration = Duration::from_secs(30);
const DEFAULT_MAX_ROLE_SCOPE_CATALOGUE_BYTES: usize = 2 * 1024 * 1024;
const DEFAULT_ROLE_SCOPE_SIGNED_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);
const DEFAULT_ROLE_SCOPE_CLOCK_LEEWAY: Duration = Duration::from_secs(30);
const DEFAULT_ROLE_SCOPE_RETRY_BACKOFF: Duration = Duration::from_secs(1);
const DEFAULT_ROLE_SCOPE_MAXIMUM_RETRY_BACKOFF: Duration = Duration::from_secs(60);
const DEFAULT_ROLE_SCOPE_MAXIMUM_STALENESS: Duration = Duration::from_secs(15 * 60);
#[cfg(feature = "auth-agql")]
const MAX_ROLE_SCOPE_MAXIMUM_STALENESS: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_JWKS_KEYS: usize = 128;
const MIN_RSA_MODULUS_BITS: usize = 2_048;
const MAX_LEEWAY: Duration = Duration::from_secs(5 * 60);
const MAX_UNKNOWN_KEY_REFRESH_COOLDOWN: Duration = Duration::from_secs(24 * 60 * 60);
#[cfg(feature = "auth-agql")]
const MAX_ACCESS_TOKEN_AUTHORIZATION_ROLES: usize = 256;
#[cfg(feature = "auth-agql")]
const MAX_ACCESS_TOKEN_AUTHORIZATION_ROLE_LENGTH: usize = 512;

/// Remote signed role-scope catalogue configuration.
#[derive(Clone)]
pub struct RoleScopeCatalogueConfig {
    url: Url,
    audience: String,
    cache_ttl: Duration,
    maximum_signed_lifetime: Duration,
    clock_skew_leeway: Duration,
    retry_backoff: Duration,
    maximum_retry_backoff: Duration,
    maximum_staleness: Duration,
    max_body_bytes: usize,
    allow_insecure_loopback_http: bool,
    request_headers: HeaderMap,
}

impl RoleScopeCatalogueConfig {
    /// Creates secure defaults for one catalogue URL and signature audience.
    pub fn new(url: impl AsRef<str>, audience: impl Into<String>) -> Result<Self, RouterError> {
        let url = Url::parse(url.as_ref()).map_err(|_| {
            invalid_configuration("role-scope catalogue URL is not a valid absolute URL")
        })?;
        Ok(Self {
            url,
            audience: audience.into(),
            cache_ttl: DEFAULT_CACHE_TTL,
            maximum_signed_lifetime: DEFAULT_ROLE_SCOPE_SIGNED_LIFETIME,
            clock_skew_leeway: DEFAULT_ROLE_SCOPE_CLOCK_LEEWAY,
            retry_backoff: DEFAULT_ROLE_SCOPE_RETRY_BACKOFF,
            maximum_retry_backoff: DEFAULT_ROLE_SCOPE_MAXIMUM_RETRY_BACKOFF,
            maximum_staleness: DEFAULT_ROLE_SCOPE_MAXIMUM_STALENESS,
            max_body_bytes: DEFAULT_MAX_ROLE_SCOPE_CATALOGUE_BYTES,
            allow_insecure_loopback_http: false,
            request_headers: HeaderMap::new(),
        })
    }

    /// Sets the soft age after which a verified snapshot is served stale while
    /// a refresh is requested. It does not constrain issuer-signed lifetime.
    pub fn with_cache_ttl(mut self, cache_ttl: Duration) -> Self {
        self.cache_ttl = cache_ttl;
        self
    }

    /// Sets how long a stale snapshot may still expand authorization roles.
    ///
    /// A snapshot becomes stale at its soft age ([`with_cache_ttl`]) or its
    /// issuer-signed expiry, whichever comes first. While refreshes fail, it
    /// keeps expanding roles for at most this long after that point. After it,
    /// role-bearing credentials are refused as unavailable until a refresh
    /// succeeds; direct-scope-only credentials are unaffected. Defaults to 15
    /// minutes, the default JWKS cache lifetime. Zero refuses role expansion as
    /// soon as the snapshot is stale. The maximum is 24 hours.
    ///
    /// [`with_cache_ttl`]: Self::with_cache_ttl
    pub fn with_maximum_staleness(mut self, maximum_staleness: Duration) -> Self {
        self.maximum_staleness = maximum_staleness;
        self
    }

    /// Sets the longest issuer-signed catalogue lifetime accepted on fetch.
    pub fn with_maximum_signed_lifetime(mut self, lifetime: Duration) -> Self {
        self.maximum_signed_lifetime = lifetime;
        self
    }

    /// Sets bounded clock-skew leeway for catalogue `iat` and `exp` checks.
    pub fn with_clock_skew_leeway(mut self, leeway: Duration) -> Self {
        self.clock_skew_leeway = leeway;
        self
    }

    /// Sets the initial and maximum delays for retries after a failed first
    /// load or requested refresh of the catalogue. Delays grow exponentially
    /// between these bounds.
    pub fn with_retry_backoff(mut self, initial: Duration, maximum: Duration) -> Self {
        self.retry_backoff = initial;
        self.maximum_retry_backoff = maximum;
        self
    }

    /// Sets the maximum accepted response body size.
    pub fn with_max_body_bytes(mut self, max_body_bytes: usize) -> Self {
        self.max_body_bytes = max_body_bytes;
        self
    }

    /// Permits plain HTTP only for an explicit loopback development endpoint.
    pub fn allow_insecure_loopback_http_for_development(mut self, allow: bool) -> Self {
        self.allow_insecure_loopback_http = allow;
        self
    }

    /// Adds one request header without exposing its value through diagnostics.
    pub fn with_request_header(
        mut self,
        name: impl AsRef<str>,
        value: impl AsRef<str>,
    ) -> Result<Self, RouterError> {
        let name = HeaderName::from_bytes(name.as_ref().as_bytes()).map_err(|_| {
            invalid_configuration("role-scope catalogue request header name is invalid")
        })?;
        let value = HeaderValue::from_str(value.as_ref()).map_err(|_| {
            invalid_configuration("role-scope catalogue request header value is invalid")
        })?;
        self.request_headers.insert(name, value);
        Ok(self)
    }

    #[cfg(feature = "auth-agql")]
    fn validate(&self, refresh_interval: Duration) -> Result<(), RouterError> {
        if self.audience.trim().is_empty() {
            return Err(invalid_configuration(
                "role-scope catalogue audience must not be empty",
            ));
        }
        if self.cache_ttl.is_zero() || refresh_interval >= self.cache_ttl {
            return Err(invalid_configuration(
                "role-scope catalogue cache TTL must be greater than the authentication refresh interval",
            ));
        }
        if self.max_body_bytes == 0 {
            return Err(invalid_configuration(
                "role-scope catalogue body limit must be greater than zero",
            ));
        }
        if self.maximum_signed_lifetime.is_zero() {
            return Err(invalid_configuration(
                "role-scope catalogue maximum signed lifetime must be greater than zero",
            ));
        }
        if self.clock_skew_leeway > MAX_LEEWAY {
            return Err(invalid_configuration(
                "role-scope catalogue clock leeway must not exceed 300 seconds",
            ));
        }
        if self.retry_backoff.is_zero() || self.maximum_retry_backoff < self.retry_backoff {
            return Err(invalid_configuration(
                "role-scope catalogue retry backoff must be greater than zero and not exceed its maximum",
            ));
        }
        if self.maximum_staleness > MAX_ROLE_SCOPE_MAXIMUM_STALENESS {
            return Err(invalid_configuration(
                "role-scope catalogue maximum staleness must not exceed 86400 seconds",
            ));
        }
        validate_public_resource_url(
            &self.url,
            self.allow_insecure_loopback_http,
            "role-scope catalogue",
        )
    }
}

impl fmt::Debug for RoleScopeCatalogueConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RoleScopeCatalogueConfig")
            .field("origin", &redacted_origin(&self.url))
            .field("audience", &self.audience)
            .field("cache_ttl", &self.cache_ttl)
            .field("maximum_signed_lifetime", &self.maximum_signed_lifetime)
            .field("clock_skew_leeway", &self.clock_skew_leeway)
            .field("retry_backoff", &self.retry_backoff)
            .field("maximum_retry_backoff", &self.maximum_retry_backoff)
            .field("maximum_staleness", &self.maximum_staleness)
            .field("max_body_bytes", &self.max_body_bytes)
            .field(
                "request_header_names",
                &self.request_headers.keys().collect::<Vec<_>>(),
            )
            .field(
                "allow_insecure_loopback_http",
                &self.allow_insecure_loopback_http,
            )
            .finish()
    }
}

/// Whether the project-specific JWT `scopes` array is accepted during migration.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LegacyScopeClaims {
    /// Reject credentials containing the legacy claim.
    #[default]
    Reject,
    /// Accept a well-formed legacy array. When both claims exist, their sets
    /// must be identical.
    Accept,
}

/// Injectable clock used for deterministic expiry and cache-staleness policy.
pub trait AuthenticationClock: Send + Sync + fmt::Debug + 'static {
    /// Returns the resource server's current wall-clock time.
    fn now(&self) -> SystemTime;

    /// Returns a monotonic instant for deadlines that must not move with the
    /// wall clock, such as role-scope catalogue staleness.
    ///
    /// Wall time validates signed timestamps once, when a snapshot is
    /// accepted; from then on its staleness deadline follows this clock, so
    /// moving the wall clock never reopens or extends a snapshot. The default
    /// is [`Instant::now`].
    fn monotonic_now(&self) -> Instant {
        Instant::now()
    }
}

/// System wall clock used by default.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemAuthenticationClock;

impl AuthenticationClock for SystemAuthenticationClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// Allowed asymmetric JWS signature algorithms for remote-JWKS bearer tokens
/// and signed role-scope catalogues.
///
/// Defaults to [`Self::Rs256`]. Symmetric HMAC algorithms are never accepted on
/// public-key JWKS paths.
///
/// The RFC 9964 ML-DSA variants ([`Self::MlDsa44`], [`Self::MlDsa65`], and
/// [`Self::MlDsa87`]) require the opt-in `pqc` Cargo feature (off by default,
/// backed by RustCrypto `ml-dsa` 0.1.3 via `agql-auth/pqc`, which has not had
/// an independent audit and is not FIPS 140-validated). Configuring an ML-DSA
/// algorithm without the `pqc` feature fails closed with
/// [`RouterErrorKind::InvalidConfiguration`].
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum JwsAlgorithm {
    /// RSASSA-PKCS1-v1_5 using SHA-256 (`RS256`).
    Rs256,
    /// RSASSA-PKCS1-v1_5 using SHA-384 (`RS384`).
    Rs384,
    /// RSASSA-PKCS1-v1_5 using SHA-512 (`RS512`).
    Rs512,
    /// RSASSA-PSS using SHA-256 (`PS256`).
    Ps256,
    /// RSASSA-PSS using SHA-384 (`PS384`).
    Ps384,
    /// RSASSA-PSS using SHA-512 (`PS512`).
    Ps512,
    /// ECDSA using P-256 and SHA-256 (`ES256`).
    Es256,
    /// ECDSA using P-384 and SHA-384 (`ES384`).
    Es384,
    /// EdDSA using Ed25519 (`EdDSA`).
    EdDsa,
    /// RFC 9964 ML-DSA-44 (FIPS 204, NIST security category 2).
    ///
    /// Requires the opt-in `pqc` Cargo feature.
    MlDsa44,
    /// RFC 9964 ML-DSA-65 (FIPS 204, NIST security category 3).
    ///
    /// Requires the opt-in `pqc` Cargo feature.
    MlDsa65,
    /// RFC 9964 ML-DSA-87 (FIPS 204, NIST security category 5).
    ///
    /// Requires the opt-in `pqc` Cargo feature.
    MlDsa87,
}

impl JwsAlgorithm {
    /// Returns the JOSE `alg` header identifier for this algorithm.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rs256 => "RS256",
            Self::Rs384 => "RS384",
            Self::Rs512 => "RS512",
            Self::Ps256 => "PS256",
            Self::Ps384 => "PS384",
            Self::Ps512 => "PS512",
            Self::Es256 => "ES256",
            Self::Es384 => "ES384",
            Self::EdDsa => "EdDSA",
            Self::MlDsa44 => "ML-DSA-44",
            Self::MlDsa65 => "ML-DSA-65",
            Self::MlDsa87 => "ML-DSA-87",
        }
    }

    /// Returns whether this is a post-quantum ML-DSA signature algorithm.
    pub const fn is_post_quantum(self) -> bool {
        matches!(self, Self::MlDsa44 | Self::MlDsa65 | Self::MlDsa87)
    }

    /// Parses an exact, case-sensitive JOSE `alg` header identifier into a
    /// supported asymmetric algorithm.
    pub(crate) fn from_jws_name(name: &str) -> Option<Self> {
        match name {
            "RS256" => Some(Self::Rs256),
            "RS384" => Some(Self::Rs384),
            "RS512" => Some(Self::Rs512),
            "PS256" => Some(Self::Ps256),
            "PS384" => Some(Self::Ps384),
            "PS512" => Some(Self::Ps512),
            "ES256" => Some(Self::Es256),
            "ES384" => Some(Self::Es384),
            "EdDSA" => Some(Self::EdDsa),
            "ML-DSA-44" => Some(Self::MlDsa44),
            "ML-DSA-65" => Some(Self::MlDsa65),
            "ML-DSA-87" => Some(Self::MlDsa87),
            _ => None,
        }
    }

    pub(crate) const fn to_jsonwebtoken(self) -> Option<Algorithm> {
        match self {
            Self::Rs256 => Some(Algorithm::RS256),
            Self::Rs384 => Some(Algorithm::RS384),
            Self::Rs512 => Some(Algorithm::RS512),
            Self::Ps256 => Some(Algorithm::PS256),
            Self::Ps384 => Some(Algorithm::PS384),
            Self::Ps512 => Some(Algorithm::PS512),
            Self::Es256 => Some(Algorithm::ES256),
            Self::Es384 => Some(Algorithm::ES384),
            Self::EdDsa => Some(Algorithm::EdDSA),
            Self::MlDsa44 | Self::MlDsa65 | Self::MlDsa87 => None,
        }
    }

    #[cfg(feature = "auth-agql")]
    pub(crate) const fn to_agql(self) -> Option<AgqlJwsAlgorithm> {
        match self {
            Self::Rs256 => Some(AgqlJwsAlgorithm::Rs256),
            Self::Rs384 => Some(AgqlJwsAlgorithm::Rs384),
            Self::Rs512 => Some(AgqlJwsAlgorithm::Rs512),
            Self::Ps256 => Some(AgqlJwsAlgorithm::Ps256),
            Self::Ps384 => Some(AgqlJwsAlgorithm::Ps384),
            Self::Ps512 => Some(AgqlJwsAlgorithm::Ps512),
            Self::Es256 => Some(AgqlJwsAlgorithm::Es256),
            Self::Es384 => Some(AgqlJwsAlgorithm::Es384),
            Self::EdDsa => Some(AgqlJwsAlgorithm::EdDsa),
            #[cfg(feature = "pqc")]
            Self::MlDsa44 => Some(AgqlJwsAlgorithm::MlDsa44),
            #[cfg(feature = "pqc")]
            Self::MlDsa65 => Some(AgqlJwsAlgorithm::MlDsa65),
            #[cfg(feature = "pqc")]
            Self::MlDsa87 => Some(AgqlJwsAlgorithm::MlDsa87),
            #[cfg(not(feature = "pqc"))]
            Self::MlDsa44 | Self::MlDsa65 | Self::MlDsa87 => None,
        }
    }
}

impl fmt::Display for JwsAlgorithm {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Configuration for a remote-JWKS asymmetric JWS resource server.
#[derive(Clone)]
pub struct JwksAuthenticationConfig {
    jwks_url: Url,
    issuer: String,
    audiences: Vec<String>,
    allowed_algorithms: Vec<JwsAlgorithm>,
    cache_ttl: Duration,
    refresh_interval: Duration,
    request_timeout: Duration,
    max_jwks_bytes: usize,
    leeway: Duration,
    legacy_scope_claims: LegacyScopeClaims,
    allow_insecure_loopback_http: bool,
    use_environment_proxy: bool,
    unknown_key_refresh_cooldown: Duration,
    clock: Arc<dyn AuthenticationClock>,
    role_scope_catalogue: Option<RoleScopeCatalogueConfig>,
}

impl JwksAuthenticationConfig {
    /// Creates secure defaults for one issuer and one or more audiences.
    ///
    /// Allowed signature algorithms default to `[JwsAlgorithm::Rs256]`. Use
    /// [`with_allowed_algorithms`](Self::with_allowed_algorithms) to configure
    /// additional asymmetric algorithms.
    pub fn new(
        jwks_url: impl AsRef<str>,
        issuer: impl Into<String>,
        audiences: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<Self, RouterError> {
        let jwks_url = Url::parse(jwks_url.as_ref()).map_err(|_| {
            invalid_configuration("authentication JWKS URL is not a valid absolute URL")
        })?;
        Ok(Self {
            jwks_url,
            issuer: issuer.into(),
            audiences: audiences.into_iter().map(Into::into).collect(),
            allowed_algorithms: vec![JwsAlgorithm::Rs256],
            cache_ttl: DEFAULT_CACHE_TTL,
            refresh_interval: DEFAULT_REFRESH_INTERVAL,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            max_jwks_bytes: DEFAULT_MAX_JWKS_BYTES,
            leeway: Duration::ZERO,
            legacy_scope_claims: LegacyScopeClaims::Reject,
            allow_insecure_loopback_http: false,
            use_environment_proxy: false,
            unknown_key_refresh_cooldown: DEFAULT_UNKNOWN_KEY_REFRESH_COOLDOWN,
            clock: Arc::new(SystemAuthenticationClock),
            role_scope_catalogue: None,
        })
    }

    /// Sets the asymmetric JWS signature algorithms accepted for bearer tokens
    /// and signed role-scope catalogues.
    ///
    /// Each JWKS key remains pinned to its own declared (or key-type-implied)
    /// algorithm so keys cannot be confused across algorithms even when
    /// multiple algorithms are configured. At least one algorithm is required.
    pub fn with_allowed_algorithms(
        mut self,
        algorithms: impl IntoIterator<Item = JwsAlgorithm>,
    ) -> Self {
        let mut unique = BTreeSet::new();
        self.allowed_algorithms = algorithms
            .into_iter()
            .filter(|algorithm| unique.insert(*algorithm))
            .collect();
        self
    }

    /// Returns the configured allowed signature algorithms.
    pub fn allowed_algorithms(&self) -> &[JwsAlgorithm] {
        &self.allowed_algorithms
    }

    /// Sets how long successfully loaded verification keys remain usable.
    pub fn with_cache_ttl(mut self, cache_ttl: Duration) -> Self {
        self.cache_ttl = cache_ttl;
        self
    }

    /// Sets the background public-key refresh interval.
    pub fn with_refresh_interval(mut self, refresh_interval: Duration) -> Self {
        self.refresh_interval = refresh_interval;
        self
    }

    /// Sets the bounded JWKS request timeout.
    pub fn with_request_timeout(mut self, request_timeout: Duration) -> Self {
        self.request_timeout = request_timeout;
        self
    }

    /// Sets the maximum accepted JWKS response body size.
    pub fn with_max_jwks_bytes(mut self, max_jwks_bytes: usize) -> Self {
        self.max_jwks_bytes = max_jwks_bytes;
        self
    }

    /// Sets the maximum accepted clock skew for `exp` and `nbf`.
    pub fn with_leeway(mut self, leeway: Duration) -> Self {
        self.leeway = leeway;
        self
    }

    /// Controls the explicit legacy `scopes` migration mode.
    pub fn with_legacy_scope_claims(mut self, mode: LegacyScopeClaims) -> Self {
        self.legacy_scope_claims = mode;
        self
    }

    /// Permits plain HTTP only when the JWKS destination is loopback.
    ///
    /// This exists solely for test-owned and local-development issuers.
    pub fn allow_insecure_loopback_http_for_development(mut self, allow: bool) -> Self {
        self.allow_insecure_loopback_http = allow;
        self
    }

    /// Routes JWKS and role-scope catalogue requests through the proxy named
    /// by the standard proxy environment variables.
    ///
    /// Off by default: the verification-key client connects directly and
    /// ignores `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, and `NO_PROXY`.
    pub fn use_environment_proxy(mut self, enabled: bool) -> Self {
        self.use_environment_proxy = enabled;
        self
    }

    /// Sets the minimum time between JWKS refreshes requested by bearers that
    /// name an unknown key ID. The default is 30 seconds; the maximum is one
    /// day.
    ///
    /// A bearer naming an unknown key is still refused, but it asks for one
    /// background refresh so a key the issuer has just rotated in becomes
    /// usable without waiting for the scheduled refresh. The cooldown bounds
    /// how often forged key IDs can make the router contact the issuer.
    pub fn with_unknown_key_refresh_cooldown(mut self, cooldown: Duration) -> Self {
        self.unknown_key_refresh_cooldown = cooldown;
        self
    }

    /// Installs an explicit clock for tests and host-controlled time policy.
    pub fn with_clock(mut self, clock: Arc<dyn AuthenticationClock>) -> Self {
        self.clock = clock;
        self
    }

    /// Enables verified role-to-scope expansion from a remote signed catalogue.
    pub fn with_role_scope_catalogue(mut self, catalogue: RoleScopeCatalogueConfig) -> Self {
        self.role_scope_catalogue = Some(catalogue);
        self
    }

    fn validate(&self) -> Result<(), RouterError> {
        if self.issuer.trim().is_empty() {
            return Err(invalid_configuration(
                "authentication issuer must not be empty",
            ));
        }
        if self.audiences.is_empty()
            || self
                .audiences
                .iter()
                .any(|audience| audience.trim().is_empty())
        {
            return Err(invalid_configuration(
                "authentication must configure at least one non-empty audience",
            ));
        }
        if self.allowed_algorithms.is_empty() {
            return Err(invalid_configuration(
                "authentication must configure at least one allowed JWS algorithm",
            ));
        }
        #[cfg(not(feature = "pqc"))]
        if let Some(algorithm) = self
            .allowed_algorithms
            .iter()
            .find(|algorithm| algorithm.is_post_quantum())
        {
            return Err(invalid_configuration(format!(
                "authentication algorithm `{algorithm}` requires the `pqc` feature"
            )));
        }
        if self.cache_ttl.is_zero() {
            return Err(invalid_configuration(
                "authentication JWKS cache TTL must be greater than zero",
            ));
        }
        if self.refresh_interval.is_zero() || self.refresh_interval >= self.cache_ttl {
            return Err(invalid_configuration(
                "authentication JWKS refresh interval must be greater than zero and shorter than its cache TTL",
            ));
        }
        if self.request_timeout.is_zero() {
            return Err(invalid_configuration(
                "authentication JWKS request timeout must be greater than zero",
            ));
        }
        if self.max_jwks_bytes == 0 {
            return Err(invalid_configuration(
                "authentication JWKS body limit must be greater than zero",
            ));
        }
        if self.leeway > MAX_LEEWAY {
            return Err(invalid_configuration(
                "authentication clock leeway must not exceed 300 seconds",
            ));
        }
        if self.unknown_key_refresh_cooldown.is_zero()
            || self.unknown_key_refresh_cooldown > MAX_UNKNOWN_KEY_REFRESH_COOLDOWN
        {
            return Err(invalid_configuration(
                "authentication unknown-key refresh cooldown must be greater than zero and at most one day",
            ));
        }
        validate_public_resource_url(
            &self.jwks_url,
            self.allow_insecure_loopback_http,
            "authentication JWKS",
        )?;
        #[cfg(not(feature = "auth-agql"))]
        if self.role_scope_catalogue.is_some() {
            return Err(invalid_configuration(
                "role-scope catalogue expansion requires the auth-agql feature",
            ));
        }
        #[cfg(feature = "auth-agql")]
        if let Some(catalogue) = &self.role_scope_catalogue {
            catalogue.validate(self.refresh_interval)?;
        }
        Ok(())
    }
}

impl fmt::Debug for JwksAuthenticationConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("JwksAuthenticationConfig")
            .field("jwks_origin", &redacted_origin(&self.jwks_url))
            .field("issuer", &self.issuer)
            .field("audiences", &self.audiences)
            .field("allowed_algorithms", &self.allowed_algorithms)
            .field("cache_ttl", &self.cache_ttl)
            .field("refresh_interval", &self.refresh_interval)
            .field("request_timeout", &self.request_timeout)
            .field("max_jwks_bytes", &self.max_jwks_bytes)
            .field("leeway", &self.leeway)
            .field("legacy_scope_claims", &self.legacy_scope_claims)
            .field("role_scope_catalogue", &self.role_scope_catalogue)
            .field(
                "allow_insecure_loopback_http",
                &self.allow_insecure_loopback_http,
            )
            .field("use_environment_proxy", &self.use_environment_proxy)
            .field(
                "unknown_key_refresh_cooldown",
                &self.unknown_key_refresh_cooldown,
            )
            .finish_non_exhaustive()
    }
}

/// Asymmetric JWS bearer-token validator backed by a bounded, rotating remote JWKS.
#[derive(Clone)]
pub struct JwksAuthenticationProvider {
    config: JwksAuthenticationConfig,
    client: Client,
    cache: Arc<ArcSwapOption<JwksCache>>,
    /// Serializes key-set commits so generation numbers never race even when a
    /// test harness installs keys directly without going through `refresh_keys`.
    cache_commit: Arc<Mutex<()>>,
    /// Precomputed per-algorithm `jsonwebtoken::Validation` reused on every
    /// bearer check, each pinned strictly to one configured algorithm.
    bearer_validations: Arc<BTreeMap<JwsAlgorithm, Validation>>,
    /// Notifies long-lived transports whenever key or role-catalogue generations advance.
    authority_changes: Arc<hive_router::tokio::sync::watch::Sender<u64>>,
    key_refresh_in_flight: Arc<AtomicBool>,
    /// Serializes JWKS fetch-and-commit so a slow older fetch can never
    /// replace a newer key set.
    key_refresh_round: Arc<futures::lock::Mutex<()>>,
    last_unknown_key_refresh: Arc<RwLock<Option<SystemTime>>>,
    #[cfg(feature = "auth-agql")]
    role_scope_cache: Arc<ArcSwapOption<RoleScopeCache>>,
    /// Serializes role-scope catalogue commits so generation numbers are
    /// derived from and stored atomically with each accepted snapshot.
    #[cfg(feature = "auth-agql")]
    role_scope_commit: Arc<Mutex<()>>,
    /// Serializes catalogue fetch-and-commit so a slow older fetch can never
    /// replace a newer snapshot.
    #[cfg(feature = "auth-agql")]
    role_scope_round: Arc<futures::lock::Mutex<()>>,
    #[cfg(feature = "auth-agql")]
    role_scope_refresh_in_flight: Arc<AtomicBool>,
    #[cfg(feature = "auth-agql")]
    role_scope_refresh_failures: Arc<AtomicU64>,
    #[cfg(feature = "auth-agql")]
    role_scope_retry_after: Arc<RwLock<Option<SystemTime>>>,
    #[cfg(feature = "auth-agql")]
    role_scope_stale_serves: Arc<AtomicU64>,
    #[cfg(feature = "auth-agql")]
    role_scope_stale_refusals: Arc<AtomicU64>,
    #[cfg(feature = "auth-agql")]
    role_scope_refresh_failure_total: Arc<AtomicU64>,
    #[cfg(feature = "auth-agql")]
    role_scope_load_retry: Arc<RoleScopeLoadRetry>,
}

impl JwksAuthenticationProvider {
    /// Builds a provider without contacting the issuer. Router preparation
    /// performs the mandatory initial JWKS load before readiness, and one
    /// attempt to load the role-scope catalogue, if one is configured.
    pub fn new(config: JwksAuthenticationConfig) -> Result<Self, RouterError> {
        config.validate()?;
        let mut client = Client::builder()
            .user_agent(USER_AGENT)
            .redirect(Policy::none())
            .timeout(config.request_timeout);
        if !config.use_environment_proxy {
            client = client.no_proxy();
        }
        let client = client.build().map_err(|_| {
            invalid_configuration("failed to construct the authentication JWKS client")
        })?;
        let mut bearer_validations = BTreeMap::new();
        for &algorithm in &config.allowed_algorithms {
            let Some(jwt_algorithm) = algorithm.to_jsonwebtoken() else {
                continue;
            };
            let mut validation = Validation::new(jwt_algorithm);
            validation.algorithms = vec![jwt_algorithm];
            validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
            validation.set_issuer(&[config.issuer.as_str()]);
            validation.set_audience(&config.audiences);
            // Time policy uses the explicit router clock below.
            validation.validate_exp = false;
            validation.validate_nbf = false;
            bearer_validations.insert(algorithm, validation);
        }
        let (authority_changes, _) = hive_router::tokio::sync::watch::channel(0_u64);
        Ok(Self {
            config,
            client,
            cache: Arc::new(ArcSwapOption::empty()),
            cache_commit: Arc::new(Mutex::new(())),
            bearer_validations: Arc::new(bearer_validations),
            authority_changes: Arc::new(authority_changes),
            key_refresh_in_flight: Arc::new(AtomicBool::new(false)),
            key_refresh_round: Arc::new(futures::lock::Mutex::new(())),
            last_unknown_key_refresh: Arc::new(RwLock::new(None)),
            #[cfg(feature = "auth-agql")]
            role_scope_cache: Arc::new(ArcSwapOption::empty()),
            #[cfg(feature = "auth-agql")]
            role_scope_commit: Arc::new(Mutex::new(())),
            #[cfg(feature = "auth-agql")]
            role_scope_round: Arc::new(futures::lock::Mutex::new(())),
            #[cfg(feature = "auth-agql")]
            role_scope_refresh_in_flight: Arc::new(AtomicBool::new(false)),
            #[cfg(feature = "auth-agql")]
            role_scope_refresh_failures: Arc::new(AtomicU64::new(0)),
            #[cfg(feature = "auth-agql")]
            role_scope_retry_after: Arc::new(RwLock::new(None)),
            #[cfg(feature = "auth-agql")]
            role_scope_stale_serves: Arc::new(AtomicU64::new(0)),
            #[cfg(feature = "auth-agql")]
            role_scope_stale_refusals: Arc::new(AtomicU64::new(0)),
            #[cfg(feature = "auth-agql")]
            role_scope_refresh_failure_total: Arc::new(AtomicU64::new(0)),
            #[cfg(feature = "auth-agql")]
            role_scope_load_retry: Arc::default(),
        })
    }

    async fn refresh_keys(&self) -> Result<(), AuthenticationError> {
        // Scheduled, initial, and unknown-key refreshes run one at a time, so
        // the key set committed last is always the one fetched last.
        let _round = self.key_refresh_round.lock().await;
        let body = self
            .fetch_document(
                self.config.jwks_url.clone(),
                self.config.max_jwks_bytes,
                "JWKS",
                None,
            )
            .await?;
        let (keys, fingerprint) = parse_jwks(&body, &self.config)?;
        let loaded_at = self.config.clock.now();
        self.commit_key_set(keys, fingerprint, loaded_at)
    }

    fn commit_key_set(
        &self,
        keys: DecodingKeyMap,
        fingerprint: [u8; 32],
        loaded_at: SystemTime,
    ) -> Result<(), AuthenticationError> {
        let _commit = self
            .cache_commit
            .lock()
            .map_err(|_| AuthenticationError::unavailable("JWKS cache is unavailable"))?;
        let previous = self.cache.load();
        let changed = previous
            .as_ref()
            .is_none_or(|previous| previous.fingerprint != fingerprint);
        let generation = match (previous.as_deref(), changed) {
            (Some(previous), false) => previous.generation,
            (Some(previous), true) => previous.generation.wrapping_add(1),
            (None, _) => 1,
        };
        self.cache.store(Some(Arc::new(JwksCache {
            loaded_at,
            keys,
            fingerprint,
            generation,
        })));
        if changed {
            self.authority_changes
                .send_modify(|seq| *seq = seq.wrapping_add(1));
        }
        Ok(())
    }

    async fn fetch_document(
        &self,
        url: Url,
        maximum_bytes: usize,
        resource: &'static str,
        request_headers: Option<&HeaderMap>,
    ) -> Result<Vec<u8>, AuthenticationError> {
        let mut request = self.client.get(url);
        if let Some(headers) = request_headers {
            request = request.headers(headers.clone());
        }
        let response = fetch_bounded(
            request,
            maximum_bytes,
            false,
            |_| Ok(()),
            |error| {
                let detail = match error {
                    FetchError::Send => format!("{resource} retrieval failed"),
                    FetchError::Status(_) => {
                        format!("{resource} endpoint returned an unsuccessful status")
                    }
                    FetchError::TooLarge => {
                        format!("{resource} response exceeded its configured body limit")
                    }
                    FetchError::Read => format!("{resource} response read failed"),
                };
                AuthenticationError::unavailable(detail)
            },
        )
        .await?;
        Ok(response.bytes)
    }

    #[cfg(feature = "auth-agql")]
    async fn refresh_role_scope_catalogue(&self) -> Result<(), AuthenticationError> {
        let Some(config) = &self.config.role_scope_catalogue else {
            return Ok(());
        };
        // Startup, scheduled, and requested refreshes run one at a time, so the
        // snapshot committed last is always the one fetched last.
        let _round = self.role_scope_round.lock().await;
        let body = self
            .fetch_document(
                config.url.clone(),
                config.max_body_bytes,
                "role-scope catalogue",
                Some(&config.request_headers),
            )
            .await?;
        let envelope = serde_json::from_slice::<SignedRoleScopeCatalogue>(&body).map_err(|_| {
            AuthenticationError::unavailable("role-scope catalogue document is malformed")
        })?;
        envelope.validate_structure().map_err(|_| {
            AuthenticationError::unavailable("role-scope catalogue document is invalid")
        })?;
        // Bounded, with no critical extension (RFC 7515 4.1.11), decoded once
        // before delegating cryptographic verification and binding to
        // `agql-auth`.
        let header = parse_protected_header(&envelope.signature).map_err(|_| {
            AuthenticationError::unavailable("role-scope catalogue signature header is invalid")
        })?;
        if !self.config.allowed_algorithms.contains(&header.alg) {
            return Err(AuthenticationError::unavailable(
                "role-scope catalogue signature algorithm is invalid",
            ));
        }
        if header.kid.as_deref().is_none_or(str::is_empty) {
            return Err(AuthenticationError::unavailable(
                "role-scope catalogue signature has no key ID",
            ));
        }
        let now_seconds = unix_timestamp(self.config.clock.as_ref())?;
        let now = time::OffsetDateTime::from_unix_timestamp(now_seconds).map_err(|_| {
            AuthenticationError::unavailable("authentication clock is out of range")
        })?;
        let maximum_lifetime =
            i64::try_from(config.maximum_signed_lifetime.as_secs()).map_err(|_| {
                AuthenticationError::unavailable(
                    "role-scope catalogue maximum signed lifetime is invalid",
                )
            })?;
        let clock_skew_leeway =
            i64::try_from(config.clock_skew_leeway.as_secs()).map_err(|_| {
                AuthenticationError::unavailable("role-scope catalogue clock leeway is invalid")
            })?;
        let resolver = RouterJwksKeyResolver { provider: self };
        let verified = envelope
            .verify_with_key_resolver(
                &resolver,
                &self.config.issuer,
                &config.audience,
                now,
                RoleScopeCatalogueValidationOptions::default()
                    .with_maximum_lifetime_seconds(maximum_lifetime)
                    .with_clock_skew_leeway_seconds(clock_skew_leeway),
            )
            .map_err(|_| {
                AuthenticationError::unavailable("role-scope catalogue signature is invalid")
            })?;
        let expires_at = u64::try_from(verified.expires_at.unix_timestamp())
            // Negative expiry is handled by the same error as timestamp overflow.
            .ok()
            .and_then(|value| UNIX_EPOCH.checked_add(Duration::from_secs(value)))
            .ok_or_else(|| {
                AuthenticationError::unavailable("role-scope catalogue expiry is invalid")
            })?;
        self.commit_role_scope_catalogue(config, expires_at, verified.expansion)?;
        let failed_attempts = self.role_scope_refresh_failures.swap(0, Ordering::AcqRel);
        if failed_attempts > 0 {
            tracing::info!(
                failed_attempts,
                "role-scope catalogue loaded after failed attempts"
            );
        }
        *self.role_scope_retry_after.write().map_err(|_| {
            AuthenticationError::unavailable("role-scope catalogue retry state is unavailable")
        })? = None;
        Ok(())
    }

    #[cfg(feature = "auth-agql")]
    fn commit_role_scope_catalogue(
        &self,
        config: &RoleScopeCatalogueConfig,
        expires_at: SystemTime,
        provider: StaticRoleScopeExpansion,
    ) -> Result<u64, AuthenticationError> {
        let _commit = self.role_scope_commit.lock().map_err(|_| {
            AuthenticationError::unavailable("role-scope catalogue cache is unavailable")
        })?;
        // Wall time is read once here, to turn the signed expiry into a
        // remaining lifetime; the deadlines then follow the monotonic clock.
        let loaded_at = self.config.clock.now();
        let accepted = self.config.clock.monotonic_now();
        let signed_remaining = expires_at
            .duration_since(loaded_at)
            .unwrap_or(Duration::ZERO);
        let stale_at = accepted
            .checked_add(config.cache_ttl.min(signed_remaining))
            .unwrap_or(accepted);
        let refuse_at = stale_at
            .checked_add(config.maximum_staleness)
            .unwrap_or(stale_at);
        let generation = self
            .role_scope_cache
            .load()
            .as_deref()
            .map_or(1, |previous| previous.generation.wrapping_add(1));
        self.role_scope_cache.store(Some(Arc::new(RoleScopeCache {
            loaded_at,
            stale_at,
            refuse_at,
            generation,
            provider,
        })));
        self.authority_changes
            .send_modify(|seq| *seq = seq.wrapping_add(1));
        Ok(generation)
    }

    #[cfg(feature = "auth-agql")]
    fn request_role_scope_refresh(&self, bypass_backoff: bool) {
        if !bypass_backoff {
            let retry_after = self
                .role_scope_retry_after
                .read()
                .inspect_err(|_| {
                    tracing::warn!("could not read the role-scope catalogue refresh backoff")
                })
                .ok()
                .and_then(|retry_after| *retry_after);
            if retry_after.is_some_and(|retry_after| self.config.clock.now() < retry_after) {
                return;
            }
        }
        let Some(in_flight) = self.claim_role_scope_refresh() else {
            return;
        };
        let Ok(handle) = hive_router::tokio::runtime::Handle::try_current() else {
            return;
        };
        let provider = self.clone();
        handle.spawn(async move {
            let _in_flight = in_flight;
            provider.attempt_role_scope_refresh().await;
        });
    }

    /// Claims the right to fetch the catalogue, so requests and the startup
    /// load never fetch it at the same time. Dropping the claim releases it.
    #[cfg(feature = "auth-agql")]
    fn claim_role_scope_refresh(&self) -> Option<ClearOnDrop> {
        self.role_scope_refresh_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
            .then(|| ClearOnDrop(self.role_scope_refresh_in_flight.clone()))
    }

    /// Fetches the catalogue once. A failure, including a contained panic, is
    /// logged, counted, and starts the next retry backoff.
    #[cfg(feature = "auth-agql")]
    async fn attempt_role_scope_refresh(&self) {
        let refreshed = crate::containment::contain(
            "role-scope catalogue refresh",
            self.refresh_role_scope_catalogue(),
        )
        .await;
        let error = match refreshed {
            Some(Ok(())) => return,
            Some(Err(error)) => error,
            None => AuthenticationError::unavailable("role-scope catalogue refresh panicked"),
        };
        self.role_scope_refresh_failure_total
            .fetch_add(1, Ordering::Relaxed);
        let failure_count = self
            .role_scope_refresh_failures
            .fetch_add(1, Ordering::AcqRel)
            .saturating_add(1);
        let delay = self.role_scope_retry_delay(failure_count);
        if let Some(retry_after) = self.config.clock.now().checked_add(delay)
            && let Ok(mut state) = self.role_scope_retry_after.write()
        {
            *state = Some(retry_after);
        }
        if self.role_scope_cache.load().is_some() {
            tracing::warn!(
                error = %error,
                retry_delay_seconds = delay.as_secs(),
                "role-scope catalogue refresh failed; preserving the last verified snapshot"
            );
        } else {
            tracing::warn!(
                error = %error,
                audiences = ?self.config.audiences,
                retry_delay_seconds = delay.as_secs(),
                "role-scope catalogue could not be loaded; refusing credentials with authorization roles until a retry succeeds"
            );
        }
    }

    /// Returns the backoff after this many failed attempts in a row.
    #[cfg(feature = "auth-agql")]
    fn role_scope_retry_delay(&self, failure_count: u64) -> Duration {
        let exponent = failure_count.saturating_sub(1).min(63) as u32;
        let multiplier = 1_u64.checked_shl(exponent).unwrap_or(u64::MAX);
        self.config
            .role_scope_catalogue
            .as_ref()
            .map(|config| {
                config
                    .retry_backoff
                    .saturating_mul(multiplier.try_into().unwrap_or(u32::MAX))
                    .min(config.maximum_retry_backoff)
            })
            .unwrap_or_default()
    }

    /// Makes one attempt to load the catalogue, bounded by the request timeout.
    /// The catalogue is not a startup dependency, so a failure leaves role
    /// expansion refused and hands over to a background retry.
    #[cfg(feature = "auth-agql")]
    async fn load_role_scope_catalogue_at_start(&self) {
        if self.config.role_scope_catalogue.is_none() {
            return;
        }
        {
            // A provider that is already in use may be refreshing. Fetch anyway:
            // the caller relies on this attempt having finished.
            let _in_flight = self.claim_role_scope_refresh();
            self.attempt_role_scope_refresh().await;
        }
        if self.role_scope_cache.load().is_none() {
            self.retry_role_scope_load();
        }
    }

    /// Retries the first catalogue load in the background until one succeeds,
    /// with no request needed to ask for it. The task ends with the last
    /// handle to this provider.
    #[cfg(feature = "auth-agql")]
    fn retry_role_scope_load(&self) {
        let Ok(handle) = hive_router::tokio::runtime::Handle::try_current() else {
            return;
        };
        let mut provider = self.clone();
        // The task must not keep alive the guard that stops it.
        provider.role_scope_load_retry = Arc::default();
        let task = handle.spawn(async move {
            while provider.role_scope_cache.load().is_none() {
                let failures = provider.role_scope_refresh_failures.load(Ordering::Acquire);
                let delay = provider.role_scope_retry_delay(failures);
                hive_router::tokio::time::sleep(delay).await;
                // A request asked for an attempt meanwhile. Either it loaded the
                // catalogue, or its own backoff applies.
                if provider.role_scope_refresh_failures.load(Ordering::Acquire) != failures {
                    continue;
                }
                if let Some(_in_flight) = provider.claim_role_scope_refresh() {
                    provider.attempt_role_scope_refresh().await;
                }
            }
        });
        self.role_scope_load_retry.replace(task.abort_handle());
    }

    async fn refresh_verification_state(&self) -> Result<(), AuthenticationError> {
        let keys_result = self.refresh_keys().await;
        #[cfg(feature = "auth-agql")]
        let catalogue_result = {
            let result = self.refresh_role_scope_catalogue().await;
            if result.is_err() {
                self.role_scope_refresh_failure_total
                    .fetch_add(1, Ordering::Relaxed);
            }
            result
        };
        keys_result?;
        #[cfg(feature = "auth-agql")]
        catalogue_result?;
        Ok(())
    }

    /// Verifies a bearer and returns its principal with the generation of
    /// the key set whose key verified its signature.
    fn authenticate_verified(
        &self,
        token: &str,
    ) -> Result<(AuthenticatedPrincipal, u64), AuthenticationError> {
        if token.len() > MAX_BEARER_TOKEN_BYTES {
            return Err(invalid_token());
        }
        // Refuse an oversized header, or one that names `crit` at all (RFC
        // 7515 4.1.11), and extract `alg`/`kid` in a single decode before any
        // key lookup.
        let header = parse_protected_header(token).map_err(|_| invalid_token())?;
        let algorithm = header.alg;
        if !self.config.allowed_algorithms.contains(&algorithm) {
            return Err(invalid_token());
        }
        let kid = header.kid.as_deref().ok_or_else(invalid_token)?;
        if kid.is_empty() {
            return Err(invalid_token());
        }
        let (key, key_generation) = self.verification_key_with_generation(kid)?;
        // A key verifies only the exact algorithm it was registered with.
        if key.algorithm != algorithm {
            return Err(invalid_token());
        }
        let claims = match &key.material {
            CachedKeyMaterial::Classical { decoding_key, .. } => {
                let validation = self
                    .bearer_validations
                    .get(&algorithm)
                    .ok_or_else(invalid_token)?;
                decode::<JwtClaims>(token, decoding_key, validation)
                    .map_err(|_| invalid_token())?
                    .claims
            }
            #[cfg(feature = "pqc")]
            CachedKeyMaterial::MlDsa { verifying_key, .. } => {
                let payload = verifying_key
                    .verify_compact_jws(token)
                    .map_err(|_| invalid_token())?;
                serde_json::from_slice::<JwtClaims>(&payload).map_err(|_| invalid_token())?
            }
        };
        // `iss` is one string (RFC 7519 4.1.1). The library also accepts an
        // array that contains the issuer; the typed claim refuses one.
        if claims.iss != self.config.issuer {
            return Err(invalid_token());
        }
        if !claims.aud.matches(&self.config.audiences) {
            return Err(invalid_token());
        }
        validate_time_claims(&claims, self.config.clock.as_ref(), self.config.leeway)?;
        let scopes = parse_scope_claims(&claims.additional, self.config.legacy_scope_claims)?;
        #[cfg(feature = "auth-agql")]
        let (scopes, authority_valid_until) =
            self.expand_roles(&claims.authorization_roles, scopes)?;
        let expires_at = UNIX_EPOCH
            .checked_add(Duration::from_secs(claims.exp))
            .ok_or_else(invalid_token)?;
        let principal = AuthenticatedPrincipal::new(claims.sub, scopes, Some(expires_at))?;
        #[cfg(feature = "auth-agql")]
        let principal = match authority_valid_until {
            Some((deadline, generation)) => principal
                .with_authority_valid_until(deadline)
                .with_authority_generation(generation),
            None => principal,
        };
        Ok((principal, key_generation))
    }

    /// Returns the key with the generation of the key set it was read from.
    /// Both come from one atomic `JwksCache` snapshot, so they always agree
    /// without taking a lock.
    fn verification_key_with_generation(
        &self,
        kid: &str,
    ) -> Result<(CachedVerificationKey, u64), AuthenticationError> {
        let (key, generation) =
            self.with_fresh_cache(|cache| (cache.keys.get(kid).cloned(), cache.generation))?;
        key.map(|key| (key, generation)).ok_or_else(|| {
            self.request_unknown_key_refresh();
            AuthenticationError::invalid_credential("bearer credential references an unknown key")
        })
    }

    /// Runs `read` on the loaded key set while it is younger than `cache_ttl`.
    fn with_fresh_cache<T>(
        &self,
        read: impl FnOnce(&JwksCache) -> T,
    ) -> Result<T, AuthenticationError> {
        let now = self.config.clock.now();
        let cache = self
            .cache
            .load_full()
            .ok_or_else(|| AuthenticationError::unavailable("JWKS cache is not initialized"))?;
        let age = now.duration_since(cache.loaded_at).map_err(|_| {
            AuthenticationError::unavailable("authentication clock moved before JWKS load time")
        })?;
        if age >= self.config.cache_ttl {
            return Err(AuthenticationError::unavailable("JWKS cache is stale"));
        }
        Ok(read(&cache))
    }

    /// Starts one background JWKS refresh after a bearer names an unknown key
    /// ID, at most once per configured cooldown. The refused request is not
    /// retried; later requests see the refreshed key set.
    fn request_unknown_key_refresh(&self) {
        if self
            .key_refresh_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let now = self.config.clock.now();
        let due = self
            .last_unknown_key_refresh
            .write()
            .inspect_err(|_| {
                tracing::warn!("could not update the unknown-key JWKS refresh cooldown")
            })
            .ok()
            .is_some_and(|mut last| {
                let due = last.is_none_or(|previous| {
                    previous
                        .checked_add(self.config.unknown_key_refresh_cooldown)
                        .is_some_and(|next| now >= next)
                });
                if due {
                    *last = Some(now);
                }
                due
            });
        let handle = hive_router::tokio::runtime::Handle::try_current();
        let (true, Ok(handle)) = (due, handle) else {
            self.key_refresh_in_flight.store(false, Ordering::Release);
            return;
        };
        let provider = self.clone();
        // Moved into the task, so a panic, a cancelled task, or a runtime that
        // drops it unpolled still clears the flag.
        let in_flight = ClearOnDrop(self.key_refresh_in_flight.clone());
        handle.spawn(async move {
            let _in_flight = in_flight;
            if let Err(error) = provider.refresh_keys().await {
                tracing::warn!(
                    error = %error,
                    "unknown-key JWKS refresh failed; preserving last-known-good verification keys"
                );
            }
        });
    }

    #[cfg(feature = "auth-agql")]
    /// Expands authorization roles. With roles, also returns the snapshot's
    /// monotonic refusal deadline and generation.
    fn expand_roles(
        &self,
        roles: &[String],
        direct_scopes: Vec<String>,
    ) -> Result<(Vec<String>, Option<ExpansionAuthority>), AuthenticationError> {
        if roles.is_empty() {
            return Ok((direct_scopes, None));
        }
        let Some(config) = &self.config.role_scope_catalogue else {
            return Err(AuthenticationError::unavailable(
                "role-scope catalogue is not configured for authorization-role grants",
            ));
        };
        let now = self.config.clock.now();
        let Some(cache) = self.role_scope_cache.load_full() else {
            self.request_role_scope_refresh(false);
            return Err(AuthenticationError::unavailable(
                "role-scope catalogue cache is not initialized",
            ));
        };
        // A wall clock behind the load time still fails closed.
        now.duration_since(cache.loaded_at).map_err(|_| {
            AuthenticationError::unavailable(
                "authentication clock moved before role-scope catalogue load time",
            )
        })?;
        let monotonic_now = self.config.clock.monotonic_now();
        if monotonic_now >= cache.stale_at {
            let staleness = monotonic_now.saturating_duration_since(cache.stale_at);
            if monotonic_now >= cache.refuse_at {
                let count = self
                    .role_scope_stale_refusals
                    .fetch_add(1, Ordering::Relaxed)
                    .saturating_add(1);
                if count == 1 || count.is_power_of_two() {
                    tracing::warn!(
                        stale_refusal_total = count,
                        stale_seconds = staleness.as_secs(),
                        maximum_staleness_seconds = config.maximum_staleness.as_secs(),
                        "refusing role expansion from a role-scope catalogue past its maximum staleness"
                    );
                }
                self.request_role_scope_refresh(false);
                return Err(AuthenticationError::unavailable(
                    "role-scope catalogue snapshot exceeded its maximum staleness",
                ));
            }
            let count = self
                .role_scope_stale_serves
                .fetch_add(1, Ordering::Relaxed)
                .saturating_add(1);
            if count == 1 || count.is_power_of_two() {
                tracing::warn!(
                    stale_serve_total = count,
                    stale_seconds = staleness.as_secs(),
                    "serving a stale signature-verified role-scope catalogue while refreshing"
                );
            }
            self.request_role_scope_refresh(false);
        }
        let expansion = cache.provider.expand_roles(roles).map_err(|error| {
            if matches!(error, RoleScopeExpansionError::UnknownRole(_)) {
                self.request_role_scope_refresh(true);
            }
            AuthenticationError::unavailable("role-scope catalogue expansion failed")
        })?;
        Ok((
            effective_scopes(direct_scopes, &expansion),
            Some((cache.refuse_at, cache.generation)),
        ))
    }

    /// Returns the process-local count of requests served from a stale but
    /// signature-verified role-scope snapshot.
    #[cfg(feature = "auth-agql")]
    pub fn role_scope_stale_serve_total(&self) -> u64 {
        self.role_scope_stale_serves.load(Ordering::Relaxed)
    }

    /// Returns the process-local count of role-bearing requests refused because
    /// the last verified role-scope snapshot was past its maximum staleness.
    #[cfg(feature = "auth-agql")]
    pub fn role_scope_stale_refusal_total(&self) -> u64 {
        self.role_scope_stale_refusals.load(Ordering::Relaxed)
    }

    /// Returns the process-local count of failed role-scope catalogue
    /// refreshes, including the first load. Unlike the retry backoff, it never resets.
    #[cfg(feature = "auth-agql")]
    pub fn role_scope_refresh_failure_total(&self) -> u64 {
        self.role_scope_refresh_failure_total
            .load(Ordering::Relaxed)
    }
}

impl fmt::Debug for JwksAuthenticationProvider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let key_count = self.cache.load().as_ref().map(|cache| cache.keys.len());
        formatter
            .debug_struct("JwksAuthenticationProvider")
            .field("config", &self.config)
            .field("cached_key_count", &key_count)
            .finish_non_exhaustive()
    }
}

impl AuthenticationProvider for JwksAuthenticationProvider {
    fn initialize(&self) -> BoxFuture<'_, Result<(), AuthenticationError>> {
        Box::pin(async move {
            self.refresh_keys().await?;
            // The catalogue's signature is verified with the keys just loaded.
            #[cfg(feature = "auth-agql")]
            self.load_role_scope_catalogue_at_start().await;
            Ok(())
        })
    }

    fn authenticate_bearer(
        &self,
        token: &str,
    ) -> Result<AuthenticatedPrincipal, AuthenticationError> {
        self.authenticate_verified(token)
            .map(|(principal, _)| principal)
    }

    fn authenticate_bearer_with_generation(
        &self,
        token: &str,
    ) -> Result<(AuthenticatedPrincipal, Option<u64>), AuthenticationError> {
        self.authenticate_verified(token)
            .map(|(principal, generation)| (principal, Some(generation)))
    }

    fn current_time(&self) -> Result<SystemTime, AuthenticationError> {
        Ok(self.config.clock.now())
    }

    fn monotonic_now(&self) -> Instant {
        self.config.clock.monotonic_now()
    }

    #[cfg(feature = "auth-agql")]
    fn authority_generation(&self) -> Option<u64> {
        self.config.role_scope_catalogue.is_some().then(|| {
            self.role_scope_cache
                .load()
                .as_deref()
                .map_or(0, |cache| cache.generation)
        })
    }

    /// Reports `None` while the key set cannot verify credentials (not yet
    /// loaded, or older than `cache_ttl` after failed refreshes), so open
    /// connections re-check instead of outliving the stale key set.
    fn verification_generation(&self) -> Option<u64> {
        self.with_fresh_cache(|cache| cache.generation).ok()
    }

    fn refresh_interval(&self) -> Option<Duration> {
        Some(self.config.refresh_interval)
    }

    fn accepted_audiences(&self) -> Option<&[String]> {
        Some(&self.config.audiences)
    }

    fn refresh(&self) -> BoxFuture<'_, Result<(), AuthenticationError>> {
        Box::pin(async move {
            let result = self.refresh_verification_state().await;
            if let Err(error) = &result {
                tracing::warn!(
                    error = %error,
                    "authentication refresh failed; preserving last-known-good verification state"
                );
            }
            result
        })
    }

    fn wait_for_authority_change(&self) -> Option<BoxFuture<'_, ()>> {
        let mut rx = self.authority_changes.subscribe();
        Some(Box::pin(async move {
            let _ = rx.changed().await;
        }))
    }
}

/// Clears an in-flight refresh flag when the refresh task ends in any way.
struct ClearOnDrop(Arc<AtomicBool>);

impl Drop for ClearOnDrop {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Stops the background retry of the first catalogue load when the last handle
/// to its provider is dropped, or when a newer retry replaces it.
#[cfg(feature = "auth-agql")]
#[derive(Default)]
struct RoleScopeLoadRetry(Mutex<Option<hive_router::tokio::task::AbortHandle>>);

#[cfg(feature = "auth-agql")]
impl RoleScopeLoadRetry {
    fn replace(&self, task: hive_router::tokio::task::AbortHandle) {
        let previous = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replace(task);
        if let Some(previous) = previous {
            previous.abort();
        }
    }
}

#[cfg(feature = "auth-agql")]
impl Drop for RoleScopeLoadRetry {
    fn drop(&mut self) {
        let task = self
            .0
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(task) = task {
            task.abort();
        }
    }
}

/// Adapts the router's bounded, clock-controlled JWKS cache to `agql-auth`'s
/// [`AccessTokenKeyResolver`] contract for signed role-scope catalogue
/// verification across classical and (with `pqc`) RFC 9964 ML-DSA keys.
#[cfg(feature = "auth-agql")]
struct RouterJwksKeyResolver<'a> {
    provider: &'a JwksAuthenticationProvider,
}

#[cfg(feature = "auth-agql")]
impl fmt::Debug for RouterJwksKeyResolver<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RouterJwksKeyResolver")
            .field(
                "allowed_algorithms",
                &self.provider.config.allowed_algorithms,
            )
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "auth-agql")]
impl AccessTokenKeyResolver for RouterJwksKeyResolver<'_> {
    fn resolve(&self, kid: Option<&str>) -> AuthResult<ResolvedKey> {
        let kid = kid
            .filter(|kid| !kid.is_empty())
            .ok_or(AuthError::InvalidAccessToken)?;
        let (key, _) = self
            .provider
            .verification_key_with_generation(kid)
            .map_err(|error| match error.kind() {
                crate::AuthenticationErrorKind::Unavailable => AuthError::AuthServiceUnavailable,
                crate::AuthenticationErrorKind::InvalidCredential => AuthError::InvalidAccessToken,
            })?;
        let algorithm = key
            .algorithm
            .to_agql()
            .ok_or(AuthError::InvalidAccessToken)?;
        ResolvedKey::new(key.agql_key(), algorithm, Some(kid.to_owned()))
            .map_err(|_| AuthError::InvalidAccessToken)
    }

    fn known_algorithms(&self) -> Option<Vec<AgqlJwsAlgorithm>> {
        let algorithms = self
            .provider
            .config
            .allowed_algorithms
            .iter()
            .copied()
            .filter_map(JwsAlgorithm::to_agql)
            .collect::<Vec<_>>();
        (!algorithms.is_empty()).then_some(algorithms)
    }
}

#[cfg(feature = "pqc")]
enum MlDsaVerifyingKey {
    MlDsa44(Box<MlDsaKey<MlDsa44>>),
    MlDsa65(Box<MlDsaKey<MlDsa65>>),
    MlDsa87(Box<MlDsaKey<MlDsa87>>),
}

#[cfg(feature = "pqc")]
const fn base64url_len(bytes: usize) -> usize {
    (bytes * 4).div_ceil(3)
}

#[cfg(feature = "pqc")]
impl MlDsaVerifyingKey {
    fn from_akp_pub(algorithm: JwsAlgorithm, pub_b64: &str) -> Result<Self, AuthenticationError> {
        let invalid =
            || AuthenticationError::unavailable("JWKS document contains a malformed AKP key");
        let expected_len = match algorithm {
            JwsAlgorithm::MlDsa44 => 1312,
            JwsAlgorithm::MlDsa65 => 1952,
            JwsAlgorithm::MlDsa87 => 2592,
            _ => return Err(invalid()),
        };
        if pub_b64.len() != base64url_len(expected_len) {
            return Err(invalid());
        }
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(pub_b64)
            .map_err(|_| invalid())?;
        if bytes.len() != expected_len {
            return Err(invalid());
        }
        match algorithm {
            JwsAlgorithm::MlDsa44 => decode_ml_dsa_verifying_key::<MlDsa44>(&bytes)
                .map(Self::MlDsa44)
                .ok_or_else(invalid),
            JwsAlgorithm::MlDsa65 => decode_ml_dsa_verifying_key::<MlDsa65>(&bytes)
                .map(Self::MlDsa65)
                .ok_or_else(invalid),
            JwsAlgorithm::MlDsa87 => decode_ml_dsa_verifying_key::<MlDsa87>(&bytes)
                .map(Self::MlDsa87)
                .ok_or_else(invalid),
            _ => Err(invalid()),
        }
    }

    const fn signature_len(&self) -> usize {
        match self {
            Self::MlDsa44(_) => 2420,
            Self::MlDsa65(_) => 3309,
            Self::MlDsa87(_) => 4627,
        }
    }

    /// Verifies an RFC 9964 compact JWS signature over a token whose protected
    /// header has already been validated, returning the decoded payload bytes.
    ///
    /// Exact encoded and decoded FIPS 204 signature lengths are checked before
    /// any lattice arithmetic, and verification uses the empty JOSE context
    /// string required by RFC 9964 Section 5.
    fn verify_compact_jws(&self, token: &str) -> Result<Vec<u8>, ()> {
        let mut parts = token.split('.');
        let (Some(header_b64), Some(payload_b64), Some(signature_b64), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(());
        };
        let expected_sig_len = self.signature_len();
        if signature_b64.len() != base64url_len(expected_sig_len) {
            return Err(());
        }
        let signature = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(signature_b64)
            .map_err(|_| ())?;
        if signature.len() != expected_sig_len {
            return Err(());
        }
        let signing_input = &token[..header_b64.len() + 1 + payload_b64.len()];
        let valid = match self {
            Self::MlDsa44(key) => verify_ml_dsa_with(key, signing_input.as_bytes(), &signature),
            Self::MlDsa65(key) => verify_ml_dsa_with(key, signing_input.as_bytes(), &signature),
            Self::MlDsa87(key) => verify_ml_dsa_with(key, signing_input.as_bytes(), &signature),
        };
        if !valid {
            return Err(());
        }
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload_b64)
            .map_err(|_| ())
    }
}

#[cfg(feature = "pqc")]
fn decode_ml_dsa_verifying_key<P: MlDsaParams>(bytes: &[u8]) -> Option<Box<MlDsaKey<P>>> {
    let encoded = EncodedVerifyingKey::<P>::try_from(bytes).ok()?;
    Some(Box::new(MlDsaKey::<P>::decode(&encoded)))
}

#[cfg(feature = "pqc")]
fn verify_ml_dsa_with<P: MlDsaParams>(key: &MlDsaKey<P>, message: &[u8], signature: &[u8]) -> bool {
    let Ok(signature) = MlDsaSignature::<P>::try_from(signature) else {
        return false;
    };
    // RFC 9964 Section 5: the ML-DSA context string is empty for JOSE.
    key.verify_with_context(message, &[], &signature)
}

/// A JWKS document whose keys are parsed one at a time, so one key of an
/// unsupported or future public type (such as RFC 9964 `kty: "AKP"`) does not
/// invalidate the rest while symmetric, leaked-private, and malformed keys
/// still fail closed.
#[derive(Deserialize)]
struct RawJwkSet {
    keys: Vec<JsonValue>,
}

#[derive(Clone)]
enum CachedKeyMaterial {
    Classical {
        decoding_key: Arc<DecodingKey>,
        #[cfg(feature = "auth-agql")]
        agql_key: VerificationKey,
    },
    #[cfg(feature = "pqc")]
    MlDsa {
        agql_key: VerificationKey,
        verifying_key: Arc<MlDsaVerifyingKey>,
    },
}

#[derive(Clone)]
struct CachedVerificationKey {
    algorithm: JwsAlgorithm,
    material: CachedKeyMaterial,
}

#[cfg(feature = "auth-agql")]
impl CachedVerificationKey {
    fn agql_key(&self) -> VerificationKey {
        match &self.material {
            CachedKeyMaterial::Classical { agql_key, .. } => agql_key.clone(),
            #[cfg(feature = "pqc")]
            CachedKeyMaterial::MlDsa { agql_key, .. } => agql_key.clone(),
        }
    }
}

type DecodingKeyMap = BTreeMap<String, CachedVerificationKey>;

struct JwksCache {
    loaded_at: SystemTime,
    keys: DecodingKeyMap,
    fingerprint: [u8; 32],
    generation: u64,
}

/// The refusal deadline and generation of the snapshot a role expansion used.
#[cfg(feature = "auth-agql")]
type ExpansionAuthority = (Instant, u64);

#[cfg(feature = "auth-agql")]
struct RoleScopeCache {
    loaded_at: SystemTime,
    /// Monotonic point where the snapshot turns stale: its soft age or its
    /// signed expiry, whichever is first, measured from acceptance.
    stale_at: Instant,
    /// Monotonic point after which it no longer expands roles.
    refuse_at: Instant,
    /// Acceptance order of this snapshot.
    generation: u64,
    provider: StaticRoleScopeExpansion,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum JwtAudienceClaim {
    One(String),
    Many(Vec<String>),
}

impl JwtAudienceClaim {
    fn matches(&self, expected: &[String]) -> bool {
        match self {
            Self::One(audience) => expected.iter().any(|allowed| allowed == audience),
            Self::Many(audiences) => audiences
                .iter()
                .any(|audience| expected.iter().any(|allowed| allowed == audience)),
        }
    }
}

#[derive(Deserialize)]
struct JwtClaims {
    iss: String,
    sub: String,
    aud: JwtAudienceClaim,
    exp: u64,
    #[serde(default)]
    nbf: Option<u64>,
    #[cfg(feature = "auth-agql")]
    #[serde(default, deserialize_with = "deserialize_roles")]
    authorization_roles: Vec<String>,
    #[serde(flatten)]
    additional: BTreeMap<String, JsonValue>,
}

#[cfg(feature = "auth-agql")]
fn deserialize_roles<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let mut roles = Vec::<String>::deserialize(deserializer)?;
    if roles.len() > MAX_ACCESS_TOKEN_AUTHORIZATION_ROLES
        || roles.iter().any(|role| {
            role.is_empty()
                || role.len() > MAX_ACCESS_TOKEN_AUTHORIZATION_ROLE_LENGTH
                || role
                    .bytes()
                    .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
        })
    {
        return Err(serde::de::Error::custom(
            "invalid access-token authorization roles",
        ));
    }
    roles.sort();
    roles.dedup();
    Ok(roles)
}

/// Largest compact JWS bearer token accepted by the router's direct providers
/// (32 KiB).
///
/// ML-DSA-65 tokens are ~4.9 KiB and ML-DSA-87 tokens are ~6.7 KiB; even with
/// a full 16 KiB `scope` claim and base64url overhead, legitimate PQ tokens
/// stay well within 32 KiB while oversized inputs fail closed before base64,
/// JSON, or signature work.
pub(crate) const MAX_BEARER_TOKEN_BYTES: usize = 32 * 1024;

/// Largest encoded protected header the router decodes: 8 KiB of base64url,
/// about 6 KiB of JSON.
///
/// The router reads only `alg`, `kid` and `crit` from a header, and the
/// headers its issuers write are well under 1 KiB. HTTP, WebSocket and
/// catalogue-fetch limits bound their own inputs, but a provider can also be
/// called directly, so the header is bounded here before it is decoded.
pub(crate) const MAX_PROTECTED_HEADER_BYTES: usize = 8 * 1024;

struct ParsedProtectedHeader {
    alg: JwsAlgorithm,
    kid: Option<String>,
}

impl<'de> serde::Deserialize<'de> for ParsedProtectedHeader {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct HeaderVisitor;

        impl<'de> serde::de::Visitor<'de> for HeaderVisitor {
            type Value = ParsedProtectedHeader;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JWS protected header object")
            }

            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Self::Value, M::Error> {
                use serde::de::Error as _;
                let mut alg: Option<JwsAlgorithm> = None;
                let mut kid: Option<Option<String>> = None;
                let mut b64_seen = false;
                let mut typ_seen = false;
                while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                    match key.as_ref() {
                        "crit" => {
                            return Err(M::Error::custom(
                                "critical JWS header extensions are not supported",
                            ));
                        }
                        "b64" => {
                            if b64_seen {
                                return Err(M::Error::duplicate_field("b64"));
                            }
                            b64_seen = true;
                            let encoded = map.next_value::<bool>()?;
                            if !encoded {
                                return Err(M::Error::custom(
                                    "unencoded JWS payloads are not supported",
                                ));
                            }
                        }
                        "typ" => {
                            if typ_seen {
                                return Err(M::Error::duplicate_field("typ"));
                            }
                            typ_seen = true;
                            let _: Option<std::borrow::Cow<'de, str>> = map.next_value()?;
                        }
                        "alg" => {
                            if alg.is_some() {
                                return Err(M::Error::duplicate_field("alg"));
                            }
                            let raw = map.next_value::<std::borrow::Cow<'de, str>>()?;
                            let parsed =
                                JwsAlgorithm::from_jws_name(raw.as_ref()).ok_or_else(|| {
                                    M::Error::custom("unsupported JWS signature algorithm")
                                })?;
                            alg = Some(parsed);
                        }
                        "kid" => {
                            if kid.is_some() {
                                return Err(M::Error::duplicate_field("kid"));
                            }
                            kid = Some(map.next_value()?);
                        }
                        _ => {
                            let _: serde::de::IgnoredAny = map.next_value()?;
                        }
                    }
                }
                let alg = alg.ok_or_else(|| M::Error::missing_field("alg"))?;
                Ok(ParsedProtectedHeader {
                    alg,
                    kid: kid.flatten(),
                })
            }
        }

        deserializer.deserialize_map(HeaderVisitor)
    }
}

fn decode_protected_header_bytes(token: &str) -> Result<Vec<u8>, ()> {
    use base64::Engine as _;
    let end = token
        .bytes()
        .take(MAX_PROTECTED_HEADER_BYTES + 1)
        .position(|byte| byte == b'.')
        .ok_or(())?;
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(&token[..end])
        .map_err(|_| ())
}

fn parse_protected_header(token: &str) -> Result<ParsedProtectedHeader, ()> {
    let bytes = decode_protected_header_bytes(token)?;
    serde_json::from_slice(&bytes).map_err(|_| ())
}

/// Whether a compact JWS's protected header must be refused before any
/// signature or key work: it is longer than [`MAX_PROTECTED_HEADER_BYTES`]
/// encoded, it is not base64url JSON object text, or it has a `crit` member
/// with any value.
///
/// The JWT library reads `"crit": null` as an absent member, so the header is
/// decoded here: any `crit` member, including `null` or an empty list, counts
/// (RFC 7515 4.1.11; the router understands no critical extension). The end
/// of the header is found without reading past the cap.
#[cfg(any(test, feature = "auth-agql"))]
pub(crate) fn refuse_protected_header(token: &str) -> bool {
    struct NoCritObject;

    impl<'de> serde::Deserialize<'de> for NoCritObject {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct Visitor;
            impl<'de> serde::de::Visitor<'de> for Visitor {
                type Value = NoCritObject;
                fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                    formatter.write_str("a JWS protected header object without crit")
                }
                fn visit_map<M: serde::de::MapAccess<'de>>(
                    self,
                    mut map: M,
                ) -> Result<Self::Value, M::Error> {
                    use serde::de::Error as _;
                    let mut b64_seen = false;
                    while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                        if key.as_ref() == "crit" {
                            return Err(M::Error::custom(
                                "critical JWS header extensions are not supported",
                            ));
                        }
                        if key.as_ref() == "b64" {
                            if b64_seen {
                                return Err(M::Error::duplicate_field("b64"));
                            }
                            b64_seen = true;
                            let encoded = map.next_value::<bool>()?;
                            if !encoded {
                                return Err(M::Error::custom(
                                    "unencoded JWS payloads are not supported",
                                ));
                            }
                            continue;
                        }
                        let _: serde::de::IgnoredAny = map.next_value()?;
                    }
                    Ok(NoCritObject)
                }
            }
            deserializer.deserialize_map(Visitor)
        }
    }

    let Ok(bytes) = decode_protected_header_bytes(token) else {
        return true;
    };
    serde_json::from_slice::<NoCritObject>(&bytes).is_err()
}

/// Whether a compact JWS bearer token must be refused before signature
/// verification: it exceeds [`MAX_BEARER_TOKEN_BYTES`] or fails
/// [`refuse_protected_header`].
#[cfg(any(test, feature = "auth-agql"))]
pub(crate) fn refuse_bearer_token(token: &str) -> bool {
    token.len() > MAX_BEARER_TOKEN_BYTES || refuse_protected_header(token)
}

fn parse_jwks(
    body: &[u8],
    config: &JwksAuthenticationConfig,
) -> Result<(DecodingKeyMap, [u8; 32]), AuthenticationError> {
    let document = serde_json::from_slice::<RawJwkSet>(body)
        .map_err(|_| AuthenticationError::unavailable("JWKS document is malformed"))?;
    validate_jwks(document, &config.allowed_algorithms)
}

#[cfg(any(test, graphql_orm_router_fuzzing))]
impl JwksAuthenticationProvider {
    /// Installs a key set as a successful JWKS fetch would, without one.
    pub(crate) fn install_key_set_for_harness(
        &self,
        document: &str,
    ) -> Result<(), AuthenticationError> {
        let (keys, fingerprint) = parse_jwks(document.as_bytes(), &self.config)?;
        let loaded_at = self.config.clock.now();
        self.commit_key_set(keys, fingerprint, loaded_at)
    }
}

/// How many keys the refresh path keeps from one JWKS document.
#[cfg(any(test, graphql_orm_router_fuzzing))]
pub(crate) fn key_set_from_document_for_harness(
    document: &[u8],
) -> Result<usize, AuthenticationError> {
    let parsed = serde_json::from_slice::<RawJwkSet>(document)
        .map_err(|_| AuthenticationError::unavailable("JWKS document is malformed"))?;
    validate_jwks(parsed, &[JwsAlgorithm::Rs256]).map(|(keys, _)| keys.len())
}

#[cfg(feature = "auth-agql")]
fn parse_agql_verification_key(
    raw: &JsonValue,
    expected_algorithm: JwsAlgorithm,
    error_message: &'static str,
) -> Result<VerificationKey, AuthenticationError> {
    let jwk_json =
        serde_json::to_string(raw).map_err(|_| AuthenticationError::unavailable(error_message))?;
    let resolved = ResolvedKey::from_jwk_json(&jwk_json)
        .map_err(|_| AuthenticationError::unavailable(error_message))?;
    if Some(resolved.algorithm) != expected_algorithm.to_agql() {
        return Err(AuthenticationError::unavailable(error_message));
    }
    Ok(resolved.key)
}

/// Keeps every usable public verification key matching `allowed_algorithms`
/// with a key ID and cleanly skips non-signing keys and valid public future
/// key types (such as RFC 9964 `kty: "AKP"` for ML-DSA when `pqc` is disabled
/// or the key's ML-DSA parameter set is not configured).
///
/// Matches `agql-auth` 0.29.0 fail-closed semantics while preserving the #486
/// mixed-JWKS availability guarantee:
/// - Every entry must be a JSON object carrying a non-blank string `kty`
///   (matching `agql-auth` 0.29.0 `JwkSet` parsing and RFC 7517 §4.1).
/// - Hard fail-closed refusals run on every entry (including non-signing
///   entries): symmetric `kty: "oct"`, HMAC `alg` (`HS256`/`HS384`/`HS512`),
///   non-string `alg`, and any leaked private key material (`"priv"`, `"d"`,
///   and RSA `"p"`/`"q"`/`"dp"`/`"dq"`/`"qi"`/`"oth"`).
/// - Non-signing entries (`use` other than `"sig"`, `key_ops` without
///   `"verify"`, both `use` and `key_ops` present, or classical `RSA`/`EC`/
///   `OKP` entries declaring a JWE encryption `alg` with neither `use` nor
///   `key_ops`) are skipped before strict structural, 2048-bit RSA modulus,
///   and `kid` checks.
/// - Every remaining signing candidate is validated strictly: non-blank string
///   `kid`, duplicate signing `kid` refusal across all key types (including
///   skipped `AKP` and other unknown `kty` keys), strict RSA/EC/OKP validation
///   (including 2048-bit RSA minimum), required `pub` on `AKP` (with exact
///   FIPS 204 length and decoding validation when `pqc` is enabled and the
///   ML-DSA parameter set is allowed), refusal of known classical/non-PQ `alg`
///   values (including encryption `alg`s and `"none"`) on `AKP` and other
///   unknown `kty` keys, and refusal of documents with zero usable verification
///   keys.
fn validate_jwks(
    document: RawJwkSet,
    allowed_algorithms: &[JwsAlgorithm],
) -> Result<(DecodingKeyMap, [u8; 32]), AuthenticationError> {
    if document.keys.is_empty() || document.keys.len() > MAX_JWKS_KEYS {
        return Err(AuthenticationError::unavailable(
            "JWKS document contains an invalid number of keys",
        ));
    }
    let mut keys = BTreeMap::new();
    let mut material = BTreeMap::<String, (JwsAlgorithm, Vec<String>)>::new();
    let mut seen_signing_kids = BTreeSet::new();
    let allow_ec = allowed_algorithms
        .iter()
        .any(|alg| matches!(alg, JwsAlgorithm::Es256 | JwsAlgorithm::Es384));
    let allow_okp = allowed_algorithms.contains(&JwsAlgorithm::EdDsa);

    for value in document.keys {
        // Consistent with `agql-auth` 0.29.0 `JwkSet` deserialization and
        // RFC 7517 §4.1: every entry must be a JSON object with a non-blank
        // string `kty`.
        let Some(object) = value.as_object() else {
            return Err(AuthenticationError::unavailable(
                "JWKS document contains a malformed key entry",
            ));
        };
        let Some(kty) = object
            .get("kty")
            .and_then(JsonValue::as_str)
            .filter(|kty| !kty.trim().is_empty())
        else {
            return Err(AuthenticationError::unavailable(
                "JWKS document contains a key with a missing or invalid key type",
            ));
        };
        // Hard fail-closed security refusals apply to every entry, including
        // non-signing encryption keys.
        if kty.eq_ignore_ascii_case("oct") {
            return Err(AuthenticationError::unavailable(
                "JWKS document must not contain symmetric keys",
            ));
        }
        if has_private_key_fields(kty, object) {
            return Err(AuthenticationError::unavailable(
                "JWKS document must not contain private key material",
            ));
        }
        let declared_alg = match object.get("alg") {
            None => None,
            Some(alg_value) => {
                let Some(alg) = alg_value.as_str() else {
                    return Err(AuthenticationError::unavailable(
                        "JWKS document contains a key with an invalid algorithm",
                    ));
                };
                if is_symmetric_alg_name(alg) {
                    return Err(AuthenticationError::unavailable(
                        "JWKS document must not contain symmetric signing algorithms",
                    ));
                }
                Some(alg)
            }
        };

        // Filter out non-signing entries before running strict structural,
        // 2048-bit RSA modulus, and `kid` checks so encryption or other
        // non-signing keys published alongside valid signing keys never break
        // JWKS refresh (#486).
        let is_classical_kty = kty.eq_ignore_ascii_case("rsa")
            || kty.eq_ignore_ascii_case("ec")
            || kty.eq_ignore_ascii_case("okp");
        let is_implicit_classical_encryption_key = is_classical_kty
            && !object.contains_key("use")
            && !object.contains_key("key_ops")
            && declared_alg.is_some_and(is_encryption_alg_name);
        if !is_signing_key_object(object) || is_implicit_classical_encryption_key {
            continue;
        }

        let raw_kid = match object.get("kid") {
            None => None,
            Some(kid_value) => {
                let Some(kid) = kid_value.as_str().filter(|kid| !kid.trim().is_empty()) else {
                    return Err(AuthenticationError::unavailable(
                        "JWKS document contains an invalid or blank key ID",
                    ));
                };
                Some(kid.to_owned())
            }
        };

        if kty.eq_ignore_ascii_case("akp") {
            let Some(pub_b64) = object
                .get("pub")
                .and_then(JsonValue::as_str)
                .filter(|public_key| !public_key.trim().is_empty())
            else {
                return Err(AuthenticationError::unavailable(
                    "JWKS document contains a malformed AKP key",
                ));
            };
            if declared_alg.is_some_and(is_incompatible_akp_alg) {
                return Err(AuthenticationError::unavailable(
                    "JWKS document contains an AKP key with an incompatible algorithm",
                ));
            }
            #[cfg(feature = "pqc")]
            if let Some(algorithm) = declared_alg
                .and_then(JwsAlgorithm::from_jws_name)
                .filter(|algorithm| algorithm.is_post_quantum())
                && allowed_algorithms.contains(&algorithm)
            {
                if kty != "AKP" {
                    return Err(AuthenticationError::unavailable(
                        "JWKS document contains a malformed AKP key",
                    ));
                }
                let jwk_json = serde_json::to_string(&value).map_err(|_| {
                    AuthenticationError::unavailable("JWKS document contains a malformed AKP key")
                })?;
                let resolved = ResolvedKey::from_jwk_json(&jwk_json).map_err(|_| {
                    AuthenticationError::unavailable("JWKS document contains a malformed AKP key")
                })?;
                if Some(resolved.algorithm) != algorithm.to_agql() {
                    return Err(AuthenticationError::unavailable(
                        "JWKS document contains an AKP key with an incompatible algorithm",
                    ));
                }
                let verifying_key = MlDsaVerifyingKey::from_akp_pub(algorithm, pub_b64)?;
                let Some(kid) = raw_kid else {
                    continue;
                };
                if !seen_signing_kids.insert(kid.clone()) {
                    return Err(AuthenticationError::unavailable(
                        "JWKS document contains duplicate key IDs",
                    ));
                }
                keys.insert(
                    kid.clone(),
                    CachedVerificationKey {
                        algorithm,
                        material: CachedKeyMaterial::MlDsa {
                            agql_key: resolved.key,
                            verifying_key: Arc::new(verifying_key),
                        },
                    },
                );
                material.insert(kid, (algorithm, vec![pub_b64.to_owned()]));
                continue;
            }
            #[cfg(not(feature = "pqc"))]
            let _ = pub_b64;
            if let Some(kid) = raw_kid
                && !seen_signing_kids.insert(kid)
            {
                return Err(AuthenticationError::unavailable(
                    "JWKS document contains duplicate key IDs",
                ));
            }
            continue;
        }

        if kty.eq_ignore_ascii_case("rsa") {
            let jwk = serde_json::from_value::<Jwk>(value.clone()).map_err(|_| {
                AuthenticationError::unavailable("JWKS document contains a malformed RSA key")
            })?;
            let AlgorithmParameters::RSA(rsa) = &jwk.algorithm else {
                return Err(AuthenticationError::unavailable(
                    "JWKS document contains a malformed RSA key",
                ));
            };
            validate_rsa_public_parameters(&rsa.n, &rsa.e)?;
            let decoding_key = DecodingKey::from_jwk(&jwk).map_err(|_| {
                AuthenticationError::unavailable("JWKS document contains a malformed RSA key")
            })?;
            let algorithm = rsa_jwk_algorithm(jwk.common.key_algorithm)?;
            let Some(kid) = raw_kid else {
                continue;
            };
            if !seen_signing_kids.insert(kid.clone()) {
                return Err(AuthenticationError::unavailable(
                    "JWKS document contains duplicate key IDs",
                ));
            }
            if !allowed_algorithms.contains(&algorithm) {
                continue;
            }
            #[cfg(feature = "auth-agql")]
            let agql_key = parse_agql_verification_key(
                &value,
                algorithm,
                "JWKS document contains a malformed RSA key",
            )?;
            keys.insert(
                kid.clone(),
                CachedVerificationKey {
                    algorithm,
                    material: CachedKeyMaterial::Classical {
                        decoding_key: Arc::new(decoding_key),
                        #[cfg(feature = "auth-agql")]
                        agql_key,
                    },
                },
            );
            material.insert(kid, (algorithm, vec![rsa.n.clone(), rsa.e.clone()]));
            continue;
        }

        if kty.eq_ignore_ascii_case("ec") {
            if !allow_ec {
                if let Some(kid) = raw_kid
                    && !seen_signing_kids.insert(kid)
                {
                    return Err(AuthenticationError::unavailable(
                        "JWKS document contains duplicate key IDs",
                    ));
                }
                continue;
            }
            let jwk = serde_json::from_value::<Jwk>(value.clone()).map_err(|_| {
                AuthenticationError::unavailable("JWKS document contains a malformed EC key")
            })?;
            let AlgorithmParameters::EllipticCurve(ec) = &jwk.algorithm else {
                return Err(AuthenticationError::unavailable(
                    "JWKS document contains a malformed EC key",
                ));
            };
            let Some(algorithm) = ec_jwk_algorithm(&ec.curve, jwk.common.key_algorithm)? else {
                continue;
            };
            let decoding_key = DecodingKey::from_jwk(&jwk).map_err(|_| {
                AuthenticationError::unavailable("JWKS document contains a malformed EC key")
            })?;
            let Some(kid) = raw_kid else {
                continue;
            };
            if !seen_signing_kids.insert(kid.clone()) {
                return Err(AuthenticationError::unavailable(
                    "JWKS document contains duplicate key IDs",
                ));
            }
            if !allowed_algorithms.contains(&algorithm) {
                continue;
            }
            #[cfg(feature = "auth-agql")]
            let agql_key = parse_agql_verification_key(
                &value,
                algorithm,
                "JWKS document contains a malformed EC key",
            )?;
            keys.insert(
                kid.clone(),
                CachedVerificationKey {
                    algorithm,
                    material: CachedKeyMaterial::Classical {
                        decoding_key: Arc::new(decoding_key),
                        #[cfg(feature = "auth-agql")]
                        agql_key,
                    },
                },
            );
            material.insert(kid, (algorithm, vec![ec.x.clone(), ec.y.clone()]));
            continue;
        }

        if kty.eq_ignore_ascii_case("okp") {
            if !allow_okp {
                if let Some(kid) = raw_kid
                    && !seen_signing_kids.insert(kid)
                {
                    return Err(AuthenticationError::unavailable(
                        "JWKS document contains duplicate key IDs",
                    ));
                }
                continue;
            }
            let jwk = serde_json::from_value::<Jwk>(value.clone()).map_err(|_| {
                AuthenticationError::unavailable("JWKS document contains a malformed OKP key")
            })?;
            let AlgorithmParameters::OctetKeyPair(okp) = &jwk.algorithm else {
                return Err(AuthenticationError::unavailable(
                    "JWKS document contains a malformed OKP key",
                ));
            };
            if okp.curve != EllipticCurve::Ed25519 {
                continue;
            }
            let algorithm = okp_jwk_algorithm(jwk.common.key_algorithm)?;
            let decoding_key = DecodingKey::from_jwk(&jwk).map_err(|_| {
                AuthenticationError::unavailable("JWKS document contains a malformed OKP key")
            })?;
            let Some(kid) = raw_kid else {
                continue;
            };
            if !seen_signing_kids.insert(kid.clone()) {
                return Err(AuthenticationError::unavailable(
                    "JWKS document contains duplicate key IDs",
                ));
            }
            if !allowed_algorithms.contains(&algorithm) {
                continue;
            }
            #[cfg(feature = "auth-agql")]
            let agql_key = parse_agql_verification_key(
                &value,
                algorithm,
                "JWKS document contains a malformed OKP key",
            )?;
            keys.insert(
                kid.clone(),
                CachedVerificationKey {
                    algorithm,
                    material: CachedKeyMaterial::Classical {
                        decoding_key: Arc::new(decoding_key),
                        #[cfg(feature = "auth-agql")]
                        agql_key,
                    },
                },
            );
            material.insert(kid, (algorithm, vec![okp.x.clone()]));
            continue;
        }

        // Apply the same incompatible-algorithm refusal and signing `kid`
        // collision tracking consistently across all unrecognized future key
        // types (not only `AKP`), matching `agql-auth` 0.29.0.
        if declared_alg.is_some_and(is_incompatible_unknown_kty_alg) {
            return Err(AuthenticationError::unavailable(
                "JWKS document contains a key with an incompatible algorithm",
            ));
        }
        if let Some(kid) = raw_kid
            && !seen_signing_kids.insert(kid)
        {
            return Err(AuthenticationError::unavailable(
                "JWKS document contains duplicate key IDs",
            ));
        }
    }

    if keys.is_empty() {
        return Err(AuthenticationError::unavailable(
            "JWKS document contains no usable verification key",
        ));
    }
    let mut hasher = Sha256::new();
    for (kid, (algorithm, components)) in material {
        hasher.update((kid.len() as u64).to_be_bytes());
        hasher.update(kid.as_bytes());
        let alg = algorithm.as_str();
        hasher.update((alg.len() as u64).to_be_bytes());
        hasher.update(alg.as_bytes());
        for component in components {
            hasher.update((component.len() as u64).to_be_bytes());
            hasher.update(component.as_bytes());
        }
    }
    Ok((keys, hasher.finalize().into()))
}

fn is_symmetric_alg_name(alg: &str) -> bool {
    alg.eq_ignore_ascii_case("hs256")
        || alg.eq_ignore_ascii_case("hs384")
        || alg.eq_ignore_ascii_case("hs512")
}

fn is_encryption_alg_name(alg: &str) -> bool {
    matches!(
        alg,
        "RSA1_5"
            | "RSA-OAEP"
            | "RSA-OAEP-256"
            | "RSA-OAEP-384"
            | "RSA-OAEP-512"
            | "dir"
            | "A128KW"
            | "A192KW"
            | "A256KW"
            | "A128GCMKW"
            | "A192GCMKW"
            | "A256GCMKW"
            | "ECDH-ES"
            | "ECDH-ES+A128KW"
            | "ECDH-ES+A192KW"
            | "ECDH-ES+A256KW"
            | "PBES2-HS256+A128KW"
            | "PBES2-HS384+A192KW"
            | "PBES2-HS512+A256KW"
    )
}

fn is_incompatible_akp_alg(alg: &str) -> bool {
    JwsAlgorithm::from_jws_name(alg).is_some_and(|algorithm| !algorithm.is_post_quantum())
        || is_symmetric_alg_name(alg)
        || is_encryption_alg_name(alg)
        || alg.eq_ignore_ascii_case("none")
        || matches!(alg, "ES512" | "ES256K")
}

fn is_incompatible_unknown_kty_alg(alg: &str) -> bool {
    JwsAlgorithm::from_jws_name(alg).is_some()
        || is_symmetric_alg_name(alg)
        || is_encryption_alg_name(alg)
        || alg.eq_ignore_ascii_case("none")
        || matches!(alg, "ES512" | "ES256K")
}

fn has_private_key_fields(kty: &str, object: &serde_json::Map<String, JsonValue>) -> bool {
    object.contains_key("priv")
        || object.contains_key("d")
        || (kty.eq_ignore_ascii_case("rsa") && has_rsa_private_fields(object))
}

fn has_rsa_private_fields(object: &serde_json::Map<String, JsonValue>) -> bool {
    ["d", "p", "q", "dp", "dq", "qi", "oth"]
        .iter()
        .any(|field| object.contains_key(*field))
}

fn is_signing_key_object(object: &serde_json::Map<String, JsonValue>) -> bool {
    let has_use = object.contains_key("use");
    let has_ops = object.contains_key("key_ops");
    if has_use && has_ops {
        return false;
    }
    if let Some(use_value) = object.get("use")
        && use_value.as_str() != Some("sig")
    {
        return false;
    }
    if let Some(ops_value) = object.get("key_ops") {
        let Some(ops) = ops_value.as_array() else {
            return false;
        };
        if !ops.iter().any(|op| op.as_str() == Some("verify")) {
            return false;
        }
    }
    true
}

fn validate_rsa_public_parameters(
    modulus_b64: &str,
    exponent_b64: &str,
) -> Result<(), AuthenticationError> {
    let invalid = || AuthenticationError::unavailable("JWKS document contains a malformed RSA key");
    let modulus = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(modulus_b64)
        .map_err(|_| invalid())?;
    let first_nonzero = modulus
        .iter()
        .position(|&byte| byte != 0)
        .unwrap_or(modulus.len());
    let significant = &modulus[first_nonzero..];
    let bits = significant
        .first()
        .map(|&msb| (significant.len() - 1) * 8 + (8 - msb.leading_zeros() as usize))
        .unwrap_or(0);
    if bits < MIN_RSA_MODULUS_BITS {
        return Err(invalid());
    }
    let exponent = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(exponent_b64)
        .map_err(|_| invalid())?;
    if exponent.iter().all(|&byte| byte == 0) {
        return Err(invalid());
    }
    Ok(())
}

fn rsa_jwk_algorithm(declared: Option<KeyAlgorithm>) -> Result<JwsAlgorithm, AuthenticationError> {
    match declared {
        None | Some(KeyAlgorithm::RS256) => Ok(JwsAlgorithm::Rs256),
        Some(KeyAlgorithm::RS384) => Ok(JwsAlgorithm::Rs384),
        Some(KeyAlgorithm::RS512) => Ok(JwsAlgorithm::Rs512),
        Some(KeyAlgorithm::PS256) => Ok(JwsAlgorithm::Ps256),
        Some(KeyAlgorithm::PS384) => Ok(JwsAlgorithm::Ps384),
        Some(KeyAlgorithm::PS512) => Ok(JwsAlgorithm::Ps512),
        Some(_) => Err(AuthenticationError::unavailable(
            "JWKS document contains an RSA signing key with an incompatible algorithm",
        )),
    }
}

fn ec_jwk_algorithm(
    curve: &EllipticCurve,
    declared: Option<KeyAlgorithm>,
) -> Result<Option<JwsAlgorithm>, AuthenticationError> {
    let implied = match curve {
        EllipticCurve::P256 => JwsAlgorithm::Es256,
        EllipticCurve::P384 => JwsAlgorithm::Es384,
        _ => return Ok(None),
    };
    let declared = match declared {
        None => return Ok(Some(implied)),
        Some(KeyAlgorithm::ES256) => JwsAlgorithm::Es256,
        Some(KeyAlgorithm::ES384) => JwsAlgorithm::Es384,
        Some(_) => {
            return Err(AuthenticationError::unavailable(
                "JWKS document contains an EC signing key with an incompatible algorithm",
            ));
        }
    };
    if declared != implied {
        return Err(AuthenticationError::unavailable(
            "JWKS document contains an EC signing key with an incompatible algorithm",
        ));
    }
    Ok(Some(declared))
}

fn okp_jwk_algorithm(declared: Option<KeyAlgorithm>) -> Result<JwsAlgorithm, AuthenticationError> {
    match declared {
        None | Some(KeyAlgorithm::EdDSA) => Ok(JwsAlgorithm::EdDsa),
        Some(_) => Err(AuthenticationError::unavailable(
            "JWKS document contains an OKP signing key with an incompatible algorithm",
        )),
    }
}

fn validate_time_claims(
    claims: &JwtClaims,
    clock: &dyn AuthenticationClock,
    leeway: Duration,
) -> Result<(), AuthenticationError> {
    let now = u64::try_from(unix_timestamp(clock)?).map_err(|_| {
        AuthenticationError::unavailable("authentication clock precedes unix epoch")
    })?;
    let skew = leeway.as_secs();
    if claims.exp.saturating_add(skew) <= now {
        return Err(AuthenticationError::invalid_credential(
            "bearer credential is expired",
        ));
    }
    if claims
        .nbf
        .is_some_and(|not_before| not_before > now.saturating_add(skew))
    {
        return Err(invalid_token());
    }
    Ok(())
}

fn unix_timestamp(clock: &dyn AuthenticationClock) -> Result<i64, AuthenticationError> {
    let seconds = clock
        .now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| AuthenticationError::unavailable("authentication clock precedes unix epoch"))?
        .as_secs();
    i64::try_from(seconds)
        .map_err(|_| AuthenticationError::unavailable("authentication clock is out of range"))
}

pub(crate) fn parse_scope_claims(
    claims: &BTreeMap<String, JsonValue>,
    legacy_mode: LegacyScopeClaims,
) -> Result<Vec<String>, AuthenticationError> {
    let standard = claims.get("scope").map(parse_standard_scope).transpose()?;
    let legacy = match claims.get("scopes") {
        None => None,
        Some(_) if legacy_mode == LegacyScopeClaims::Reject => {
            return Err(AuthenticationError::invalid_credential(
                "legacy scopes claim is not accepted",
            ));
        }
        Some(value) => Some(parse_legacy_scopes(value)?),
    };
    match (standard, legacy) {
        (Some(standard), Some(legacy)) if standard != legacy => Err(
            AuthenticationError::invalid_credential("standard and legacy scope claims conflict"),
        ),
        (Some(standard), _) => Ok(standard),
        (_, Some(legacy)) => Ok(legacy),
        (None, None) => Ok(Vec::new()),
    }
}

fn parse_standard_scope(value: &JsonValue) -> Result<Vec<String>, AuthenticationError> {
    let value = value.as_str().ok_or_else(|| {
        AuthenticationError::invalid_credential("standard scope claim must be a string")
    })?;
    if value.is_empty() {
        return Err(AuthenticationError::invalid_credential(
            "standard scope claim must not be empty",
        ));
    }
    let mut scopes = value.split(' ').map(str::to_owned).collect::<Vec<_>>();
    if scopes.iter().any(|scope| !valid_scope_token(scope)) {
        return Err(AuthenticationError::invalid_credential(
            "standard scope claim is malformed",
        ));
    }
    scopes.sort();
    scopes.dedup();
    Ok(scopes)
}

fn parse_legacy_scopes(value: &JsonValue) -> Result<Vec<String>, AuthenticationError> {
    let values = value.as_array().ok_or_else(|| {
        AuthenticationError::invalid_credential("legacy scopes claim must be a string array")
    })?;
    let mut scopes = Vec::with_capacity(values.len());
    for value in values {
        let scope = value
            .as_str()
            .filter(|scope| valid_scope_token(scope))
            .ok_or_else(|| {
                AuthenticationError::invalid_credential(
                    "legacy scopes claim contains an invalid scope",
                )
            })?;
        scopes.push(scope.to_owned());
    }
    scopes.sort();
    scopes.dedup();
    Ok(scopes)
}

fn valid_scope_token(scope: &str) -> bool {
    !scope.is_empty()
        && scope
            .bytes()
            .all(|byte| matches!(byte, 0x21 | 0x23..=0x5b | 0x5d..=0x7e))
}

fn invalid_configuration(message: impl Into<String>) -> RouterError {
    RouterError::new(RouterErrorKind::InvalidConfiguration, message)
}

fn invalid_token() -> AuthenticationError {
    AuthenticationError::invalid_credential("invalid bearer credential")
}

fn validate_public_resource_url(
    url: &Url,
    allow_insecure_loopback_http: bool,
    resource: &'static str,
) -> Result<(), RouterError> {
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid_configuration(format!(
            "{resource} URL must not contain credentials, a query, or a fragment"
        )));
    }
    match url.scheme() {
        "https" => Ok(()),
        "http" if allow_insecure_loopback_http && is_loopback_url(url) => Ok(()),
        _ => Err(invalid_configuration(format!(
            "{resource} URL must use HTTPS (plain HTTP is available only for explicit loopback development)"
        ))),
    }
}

fn is_loopback_url(url: &Url) -> bool {
    match url.host_str() {
        Some("localhost") => true,
        Some(host) => host
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback()),
        None => false,
    }
}

fn redacted_origin(url: &Url) -> String {
    let host = url.host_str().unwrap_or("<invalid-host>");
    match url.port() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    }
}

#[cfg(test)]
pub(crate) mod tests;
