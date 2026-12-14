use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use hive_router::ntex;
use jsonwebtoken::{
    Algorithm, EncodingKey, Header, encode,
    jwk::{Jwk, JwkSet, PublicKeyUse},
};
use serde_json::{Value as JsonValue, json};

#[cfg(feature = "auth-agql")]
use agql_auth::{
    RoleScopeCatalogue, RoleScopeCatalogueClaims, RoleScopeDefinition, RoleScopeGrant,
    SignedRoleScopeCatalogue,
};

use super::*;
use crate::{AuthenticationErrorKind, AuthenticationProvider};

pub(crate) use crate::fuzzing::SYNTHETIC_RSA_PRIVATE_KEY as RSA_PRIVATE_KEY;

/// Deterministic wall and monotonic clocks. `set` models elapsed time: the
/// monotonic side advances by any forward wall step. `set_wall` moves only
/// the wall clock, as an operator or NTP step would.
#[derive(Debug)]
struct TestClock {
    wall: Mutex<SystemTime>,
    base: Instant,
    elapsed: Mutex<Duration>,
}

impl TestClock {
    fn at(seconds: u64) -> Self {
        Self {
            wall: Mutex::new(UNIX_EPOCH + Duration::from_secs(seconds)),
            base: Instant::now(),
            elapsed: Mutex::new(Duration::ZERO),
        }
    }

    fn set(&self, seconds: u64) {
        let target = UNIX_EPOCH + Duration::from_secs(seconds);
        let mut wall = self.wall.lock().unwrap();
        if let Ok(step) = target.duration_since(*wall) {
            *self.elapsed.lock().unwrap() += step;
        }
        *wall = target;
    }

    #[cfg(feature = "auth-agql")]
    fn set_wall(&self, seconds: u64) {
        *self.wall.lock().unwrap() = UNIX_EPOCH + Duration::from_secs(seconds);
    }

    #[cfg(feature = "auth-agql")]
    fn advance_monotonic(&self, by: Duration) {
        *self.elapsed.lock().unwrap() += by;
    }
}

impl AuthenticationClock for TestClock {
    fn now(&self) -> SystemTime {
        *self.wall.lock().unwrap()
    }

    fn monotonic_now(&self) -> Instant {
        self.base + *self.elapsed.lock().unwrap()
    }
}

struct JwksFixture {
    address: SocketAddr,
    body: Arc<Mutex<String>>,
    status: Arc<AtomicU16>,
    requests: Arc<AtomicUsize>,
    /// Holds only the next accepted request's response until
    /// [`JwksFixture::release_held_response`] or the fixture drops.
    hold_next: Arc<Mutex<Option<mpsc::Receiver<()>>>>,
    release_held: Mutex<Option<mpsc::Sender<()>>>,
    #[cfg(feature = "auth-agql")]
    last_request: Arc<Mutex<String>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl JwksFixture {
    fn start(body: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let body = Arc::new(Mutex::new(body));
        let status = Arc::new(AtomicU16::new(200));
        let requests = Arc::new(AtomicUsize::new(0));
        let hold_next = Arc::new(Mutex::new(None::<mpsc::Receiver<()>>));
        #[cfg(feature = "auth-agql")]
        let last_request = Arc::new(Mutex::new(String::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_body = body.clone();
        let thread_status = status.clone();
        let thread_requests = requests.clone();
        let thread_hold = hold_next.clone();
        #[cfg(feature = "auth-agql")]
        let thread_last_request = last_request.clone();
        let thread_stop = stop.clone();
        let thread = thread::spawn(move || {
            // Blocking accept; `Drop` sets `stop` and connects once to wake it.
            while let Ok((mut stream, _)) = listener.accept() {
                if thread_stop.load(Ordering::Acquire) {
                    return;
                }
                thread_requests.fetch_add(1, Ordering::Relaxed);
                // The response is chosen when the request arrives, so a held
                // response carries the then-current body.
                let body = thread_body.lock().unwrap().clone();
                let status = thread_status.load(Ordering::Relaxed);
                let hold = thread_hold.lock().unwrap().take();
                #[cfg(feature = "auth-agql")]
                let last_request = thread_last_request.clone();
                thread::spawn(move || {
                    let mut request = [0_u8; 2048];
                    #[cfg(feature = "auth-agql")]
                    let bytes_read = stream.read(&mut request).unwrap_or_default();
                    #[cfg(not(feature = "auth-agql"))]
                    // The client may close this test connection early.
                    let _ = stream.read(&mut request);
                    #[cfg(feature = "auth-agql")]
                    {
                        *last_request.lock().unwrap() =
                            String::from_utf8_lossy(&request[..bytes_read]).into_owned();
                    }
                    if let Some(hold) = hold {
                        // Released explicitly, or by the fixture dropping its sender.
                        let _ = hold.recv();
                    }
                    let reason = if status == 200 { "OK" } else { "Unavailable" };
                    let response = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    // A bounded client may close immediately after rejecting Content-Length.
                    // The client may close this test connection early.
                    let _ = stream.write_all(response.as_bytes());
                });
            }
        });
        Self {
            address,
            body,
            status,
            requests,
            hold_next,
            release_held: Mutex::new(None),
            #[cfg(feature = "auth-agql")]
            last_request,
            stop,
            thread: Some(thread),
        }
    }

    fn url(&self) -> String {
        format!("http://{}/jwks", self.address)
    }

    fn replace(&self, body: String) {
        *self.body.lock().unwrap() = body;
    }

    /// Holds the next accepted request's response until
    /// [`Self::release_held_response`] or until the fixture drops.
    fn hold_next_response(&self) {
        let (release, hold) = mpsc::channel();
        *self.hold_next.lock().unwrap() = Some(hold);
        *self.release_held.lock().unwrap() = Some(release);
    }

    fn release_held_response(&self) {
        drop(self.release_held.lock().unwrap().take());
    }

    fn set_status(&self, status: u16) {
        self.status.store(status, Ordering::Relaxed);
    }
}

impl Drop for JwksFixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.release_held_response();
        // Wake the blocking listener so it observes `stop`.
        let _ = TcpStream::connect(self.address);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

fn jwks(kid: &str) -> String {
    let key = EncodingKey::from_rsa_pem(RSA_PRIVATE_KEY.as_bytes()).unwrap();
    let mut jwk = Jwk::from_encoding_key(&key, Algorithm::RS256).unwrap();
    jwk.common.key_id = Some(kid.to_owned());
    jwk.common.public_key_use = Some(PublicKeyUse::Signature);
    serde_json::to_string(&JwkSet { keys: vec![jwk] }).unwrap()
}

fn token(kid: &str, claims: JsonValue) -> String {
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(kid.to_owned());
    encode(
        &header,
        &claims,
        &EncodingKey::from_rsa_pem(RSA_PRIVATE_KEY.as_bytes()).unwrap(),
    )
    .unwrap()
}

#[cfg(feature = "auth-agql")]
fn signed_catalogue(kid: &str, issued_at: i64, expires_at: i64) -> String {
    signed_catalogue_with_role(kid, issued_at, expires_at, "inventory-operator")
}

#[cfg(feature = "auth-agql")]
fn signed_catalogue_with_role(kid: &str, issued_at: i64, expires_at: i64, role_id: &str) -> String {
    let catalogue = RoleScopeCatalogue::new(
        "revision-7",
        [
            RoleScopeDefinition::new("inventory.read"),
            RoleScopeDefinition::new("inventory.write").exact_only(),
            RoleScopeDefinition::new("profile.read"),
        ],
        [RoleScopeGrant::new(
            role_id,
            "Inventory operator",
            ["inventory.read", "inventory.write"],
        )],
    );
    let claims = RoleScopeCatalogueClaims::new(
        catalogue.clone(),
        "https://issuer.test",
        "role-catalogue-clients",
        issued_at,
        expires_at,
    );
    let signature = token(kid, serde_json::to_value(claims).unwrap());
    serde_json::to_string(&SignedRoleScopeCatalogue::new(catalogue, signature)).unwrap()
}

fn claims(exp: u64) -> JsonValue {
    json!({
        "sub": "user-7",
        "iss": "https://issuer.test",
        "aud": ["graphql-router", "another-resource"],
        "exp": exp,
        "nbf": 900,
        "scope": "products.read products.7.write"
    })
}

fn provider(
    fixture: &JwksFixture,
    clock: Arc<TestClock>,
    legacy: LegacyScopeClaims,
) -> JwksAuthenticationProvider {
    let config =
        JwksAuthenticationConfig::new(fixture.url(), "https://issuer.test", ["graphql-router"])
            .unwrap()
            .with_cache_ttl(Duration::from_secs(10))
            .with_refresh_interval(Duration::from_secs(5))
            .with_legacy_scope_claims(legacy)
            .with_clock(clock)
            .allow_insecure_loopback_http_for_development(true);
    JwksAuthenticationProvider::new(config).unwrap()
}

#[cfg(feature = "auth-agql")]
fn provider_with_catalogue(
    keys: &JwksFixture,
    catalogue: &JwksFixture,
    clock: Arc<TestClock>,
) -> JwksAuthenticationProvider {
    provider_with_catalogue_config(keys, catalogue, clock, |config| config).unwrap()
}

#[cfg(feature = "auth-agql")]
fn provider_with_catalogue_config(
    keys: &JwksFixture,
    catalogue: &JwksFixture,
    clock: Arc<TestClock>,
    configure: impl FnOnce(RoleScopeCatalogueConfig) -> RoleScopeCatalogueConfig,
) -> Result<JwksAuthenticationProvider, RouterError> {
    let role_scope = configure(
        RoleScopeCatalogueConfig::new(catalogue.url(), "role-catalogue-clients")
            .unwrap()
            .with_cache_ttl(Duration::from_secs(10))
            .allow_insecure_loopback_http_for_development(true),
    );
    let config =
        JwksAuthenticationConfig::new(keys.url(), "https://issuer.test", ["graphql-router"])
            .unwrap()
            .with_cache_ttl(Duration::from_secs(100))
            .with_refresh_interval(Duration::from_secs(5))
            .with_clock(clock)
            .allow_insecure_loopback_http_for_development(true)
            .with_role_scope_catalogue(role_scope);
    JwksAuthenticationProvider::new(config)
}

fn initialize(provider: &JwksAuthenticationProvider) -> Result<(), AuthenticationError> {
    let provider = provider.clone();
    ntex::rt::System::build()
        .name("jwks-provider-test")
        .build(ntex::rt::DefaultRuntime)
        .block_on(async move { provider.initialize().await })
}

fn refresh(provider: &JwksAuthenticationProvider) -> Result<(), AuthenticationError> {
    let provider = provider.clone();
    ntex::rt::System::build()
        .name("jwks-refresh-test")
        .build(ntex::rt::DefaultRuntime)
        .block_on(async move { provider.refresh().await })
}

#[cfg(feature = "auth-agql")]
fn refresh_catalogue(provider: &JwksAuthenticationProvider) -> Result<(), AuthenticationError> {
    let provider = provider.clone();
    ntex::rt::System::build()
        .name("role-scope-refresh-test")
        .build(ntex::rt::DefaultRuntime)
        .block_on(async move { provider.refresh_role_scope_catalogue().await })
}

/// Signs `claims` under a hand-written header padded with a filler member to
/// exactly `json_bytes` bytes of header JSON.
fn token_with_header_of_length(kid: &str, json_bytes: usize, claims: &JsonValue) -> String {
    use base64::Engine as _;
    let encode = |bytes: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    let prefix = format!(r#"{{"typ":"JWT","alg":"RS256","kid":"{kid}","pad":""#);
    let filler = json_bytes - prefix.len() - 2;
    let header = format!("{prefix}{}\"}}", "p".repeat(filler));
    assert_eq!(header.len(), json_bytes);
    let message = format!(
        "{}.{}",
        encode(header.as_bytes()),
        encode(claims.to_string().as_bytes())
    );
    let signature = jsonwebtoken::crypto::sign(
        message.as_bytes(),
        &EncodingKey::from_rsa_pem(RSA_PRIVATE_KEY.as_bytes()).unwrap(),
        Algorithm::RS256,
    )
    .unwrap();
    format!("{message}.{signature}")
}

/// Review finding on #784: the protected header is bounded before it is
/// decoded. 6,144 bytes of JSON encode to exactly the 8 KiB cap.
#[test]
fn protected_header_over_its_byte_cap_is_refused_before_decoding() {
    assert_eq!(MAX_PROTECTED_HEADER_BYTES, 8 * 1024);
    let fixture = JwksFixture::start(jwks("key-a"));
    let provider = provider(
        &fixture,
        Arc::new(TestClock::at(1_000)),
        LegacyScopeClaims::Reject,
    );
    initialize(&provider).unwrap();
    let at_cap = token_with_header_of_length("key-a", 6_144, &claims(1_100));
    assert_eq!(
        at_cap.split('.').next().unwrap().len(),
        MAX_PROTECTED_HEADER_BYTES
    );
    assert_eq!(
        provider.authenticate_bearer(&at_cap).unwrap().subject(),
        "user-7"
    );
    for json_bytes in [6_145, 256 * 1024] {
        let oversized = token_with_header_of_length("key-a", json_bytes, &claims(1_100));
        assert_eq!(
            provider.authenticate_bearer(&oversized).unwrap_err().kind(),
            AuthenticationErrorKind::InvalidCredential,
            "{json_bytes} header bytes"
        );
    }
    // No header end within the cap: refused without scanning the rest.
    assert!(refuse_protected_header(&"e".repeat(1 << 20)));
}

#[test]
fn jwks_provider_validates_signature_identity_audience_time_and_scope() {
    let fixture = JwksFixture::start(jwks("key-a"));
    let clock = Arc::new(TestClock::at(1_000));
    let provider = provider(&fixture, clock, LegacyScopeClaims::Reject);
    initialize(&provider).unwrap();
    assert_eq!(fixture.requests.load(Ordering::Relaxed), 1);

    let valid = token("key-a", claims(1_100));
    let principal = provider.authenticate_bearer(&valid).unwrap();
    assert_eq!(principal.subject(), "user-7");
    assert_eq!(
        principal.scopes(),
        &["products.7.write".to_owned(), "products.read".to_owned()]
    );
    assert_eq!(
        principal.expires_at(),
        Some(UNIX_EPOCH + Duration::from_secs(1_100))
    );

    for invalid_claims in [
        {
            let mut value = claims(999);
            value["nbf"] = json!(800);
            value
        },
        {
            let mut value = claims(1_100);
            value["iss"] = json!("https://other.test");
            value
        },
        {
            let mut value = claims(1_100);
            value["aud"] = json!("another-api");
            value
        },
    ] {
        assert_eq!(
            provider
                .authenticate_bearer(&token("key-a", invalid_claims))
                .unwrap_err()
                .kind(),
            AuthenticationErrorKind::InvalidCredential
        );
    }
    assert_eq!(
        provider
            .authenticate_bearer(&token("unknown", claims(1_100)))
            .unwrap_err()
            .kind(),
        AuthenticationErrorKind::InvalidCredential
    );
    assert_eq!(
        provider
            .authenticate_bearer("not-a-jwt")
            .unwrap_err()
            .kind(),
        AuthenticationErrorKind::InvalidCredential
    );
}

#[test]
fn jwks_provider_rotates_atomically_and_rejects_stale_cache_after_refresh_failure() {
    let fixture = JwksFixture::start(jwks("key-a"));
    let clock = Arc::new(TestClock::at(2_000));
    let provider = provider(&fixture, clock.clone(), LegacyScopeClaims::Reject);
    initialize(&provider).unwrap();
    let token_a = token("key-a", claims(3_000));
    let token_b = token("key-b", claims(3_000));
    provider.authenticate_bearer(&token_a).unwrap();
    assert_eq!(
        provider.authenticate_bearer(&token_b).unwrap_err().kind(),
        AuthenticationErrorKind::InvalidCredential
    );

    fixture.replace(jwks("key-b"));
    refresh(&provider).unwrap();
    provider.authenticate_bearer(&token_b).unwrap();
    assert_eq!(
        provider.authenticate_bearer(&token_a).unwrap_err().kind(),
        AuthenticationErrorKind::InvalidCredential
    );

    fixture.set_status(503);
    assert_eq!(
        refresh(&provider).unwrap_err().kind(),
        AuthenticationErrorKind::Unavailable
    );
    // A failed refresh preserves the still-fresh complete prior key set.
    provider.authenticate_bearer(&token_b).unwrap();
    clock.set(2_010);
    assert_eq!(
        provider.authenticate_bearer(&token_b).unwrap_err().kind(),
        AuthenticationErrorKind::Unavailable
    );
}

#[test]
fn scope_claim_migration_is_explicit_and_conflicts_fail_closed() {
    let fixture = JwksFixture::start(jwks("key-a"));
    let clock = Arc::new(TestClock::at(1_000));
    let strict = provider(&fixture, clock.clone(), LegacyScopeClaims::Reject);
    initialize(&strict).unwrap();
    let legacy_only = token(
        "key-a",
        json!({
            "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
            "exp": 1_100, "scopes": ["products.read"]
        }),
    );
    assert!(strict.authenticate_bearer(&legacy_only).is_err());

    let migrating = provider(&fixture, clock, LegacyScopeClaims::Accept);
    initialize(&migrating).unwrap();
    assert_eq!(
        migrating
            .authenticate_bearer(&legacy_only)
            .unwrap()
            .scopes(),
        &["products.read".to_owned()]
    );
    let matching = token(
        "key-a",
        json!({
            "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
            "exp": 1_100, "scope": "products.write products.read",
            "scopes": ["products.read", "products.write"]
        }),
    );
    assert!(migrating.authenticate_bearer(&matching).is_ok());
    let conflicting = token(
        "key-a",
        json!({
            "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
            "exp": 1_100, "scope": "products.read", "scopes": []
        }),
    );
    assert!(migrating.authenticate_bearer(&conflicting).is_err());

    for malformed in [
        json!(" products.read"),
        json!("products.read  products.write"),
        json!(["products.read"]),
        JsonValue::Null,
    ] {
        let malformed = token(
            "key-a",
            json!({
                "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
                "exp": 1_100, "scope": malformed
            }),
        );
        assert!(migrating.authenticate_bearer(&malformed).is_err());
    }
}

#[test]
fn explicit_clock_leeway_is_bounded_and_deterministic() {
    let fixture = JwksFixture::start(jwks("key-a"));
    let clock = Arc::new(TestClock::at(1_000));
    let config =
        JwksAuthenticationConfig::new(fixture.url(), "https://issuer.test", ["graphql-router"])
            .unwrap()
            .with_cache_ttl(Duration::from_secs(10))
            .with_refresh_interval(Duration::from_secs(5))
            .with_leeway(Duration::from_secs(2))
            .with_clock(clock)
            .allow_insecure_loopback_http_for_development(true);
    let provider = JwksAuthenticationProvider::new(config).unwrap();
    initialize(&provider).unwrap();
    let mut value = claims(999);
    value["nbf"] = json!(1_002);
    assert!(provider.authenticate_bearer(&token("key-a", value)).is_ok());
}

#[test]
fn configuration_and_debug_output_keep_secure_defaults_and_redact_keys() {
    let insecure = JwksAuthenticationConfig::new(
        "http://issuer.example/jwks",
        "https://issuer.example",
        ["router"],
    )
    .unwrap();
    assert!(JwksAuthenticationProvider::new(insecure).is_err());
    let excessive_leeway = JwksAuthenticationConfig::new(
        "https://issuer.example/jwks",
        "https://issuer.example",
        ["router"],
    )
    .unwrap()
    .with_leeway(Duration::from_secs(301));
    assert!(JwksAuthenticationProvider::new(excessive_leeway).is_err());

    let fixture = JwksFixture::start(jwks("key-a"));
    let provider = provider(
        &fixture,
        Arc::new(TestClock::at(1_000)),
        LegacyScopeClaims::Reject,
    );
    initialize(&provider).unwrap();
    let diagnostics = format!("{provider:?}");
    let document = jwks("key-a");
    let modulus = serde_json::from_str::<JsonValue>(&document).unwrap()["keys"][0]["n"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!diagnostics.contains(&modulus));
    assert!(!diagnostics.contains("BEGIN RSA"));
    assert!(diagnostics.contains("cached_key_count"));
}

#[cfg(feature = "auth-agql")]
#[test]
fn signed_role_catalogue_expands_roles_and_preserves_direct_scopes() {
    let keys = JwksFixture::start(jwks("key-a"));
    let catalogue = JwksFixture::start(signed_catalogue("key-a", 1_000, 1_010));
    let clock = Arc::new(TestClock::at(1_000));
    let provider = provider_with_catalogue(&keys, &catalogue, clock);
    initialize(&provider).unwrap();
    assert_eq!(keys.requests.load(Ordering::Relaxed), 1);
    assert_eq!(catalogue.requests.load(Ordering::Relaxed), 1);

    let credential = token(
        "key-a",
        json!({
            "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
            "exp": 1_100, "scope": "profile.read",
            "roles": ["application-admin"],
            "authorization_roles": ["inventory-operator"]
        }),
    );
    assert_eq!(
        provider.authenticate_bearer(&credential).unwrap().scopes(),
        &["inventory.read", "inventory.write", "profile.read"]
    );
}

#[cfg(feature = "auth-agql")]
#[test]
fn role_catalogue_request_headers_are_applied_and_redacted() {
    let keys = JwksFixture::start(jwks("key-a"));
    let catalogue = JwksFixture::start(signed_catalogue("key-a", 1_000, 1_010));
    let role_scope = RoleScopeCatalogueConfig::new(catalogue.url(), "role-catalogue-clients")
        .unwrap()
        .with_cache_ttl(Duration::from_secs(10))
        .allow_insecure_loopback_http_for_development(true)
        .with_request_header("x-catalogue-token", "catalogue-secret")
        .unwrap();
    let config =
        JwksAuthenticationConfig::new(keys.url(), "https://issuer.test", ["graphql-router"])
            .unwrap()
            .with_cache_ttl(Duration::from_secs(100))
            .with_refresh_interval(Duration::from_secs(5))
            .with_clock(Arc::new(TestClock::at(1_000)))
            .allow_insecure_loopback_http_for_development(true)
            .with_role_scope_catalogue(role_scope);
    let provider = JwksAuthenticationProvider::new(config).unwrap();
    assert!(!format!("{provider:?}").contains("catalogue-secret"));

    initialize(&provider).unwrap();
    refresh_catalogue(&provider).unwrap();
    let request = catalogue.last_request.lock().unwrap().to_ascii_lowercase();
    assert!(request.contains("x-catalogue-token: catalogue-secret"));
}

#[cfg(feature = "auth-agql")]
#[test]
fn role_catalogue_is_mandatory_current_and_verified_for_role_bearers() {
    let keys = JwksFixture::start(jwks("key-a"));
    let catalogue = JwksFixture::start(signed_catalogue("key-a", 1_000, 1_010));
    let clock = Arc::new(TestClock::at(1_000));
    let provider = provider_with_catalogue(&keys, &catalogue, clock.clone());
    initialize(&provider).unwrap();
    refresh_catalogue(&provider).unwrap();
    let role_credential = token(
        "key-a",
        json!({
            "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
            "exp": 1_100, "authorization_roles": ["inventory-operator"]
        }),
    );
    provider.authenticate_bearer(&role_credential).unwrap();

    catalogue.set_status(503);
    assert_eq!(
        refresh(&provider).unwrap_err().kind(),
        AuthenticationErrorKind::Unavailable
    );
    provider.authenticate_bearer(&role_credential).unwrap();
    clock.set(1_010);
    assert_eq!(
        provider
            .authenticate_bearer(&role_credential)
            .unwrap()
            .scopes(),
        &["inventory.read", "inventory.write"]
    );
    assert_eq!(provider.role_scope_stale_serve_total(), 1);

    let direct_only = token(
        "key-a",
        json!({
            "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
            "exp": 1_100, "scope": "profile.read"
        }),
    );
    assert_eq!(
        provider.authenticate_bearer(&direct_only).unwrap().scopes(),
        &["profile.read"]
    );

    let malformed = token(
        "key-a",
        json!({
            "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
            "exp": 1_100, "authorization_roles": ["bad role"]
        }),
    );
    assert_eq!(
        provider.authenticate_bearer(&malformed).unwrap_err().kind(),
        AuthenticationErrorKind::InvalidCredential
    );
}

#[cfg(feature = "auth-agql")]
#[test]
fn stale_role_catalogue_is_refused_after_its_maximum_staleness() {
    let keys = JwksFixture::start(jwks("key-a"));
    // Signed expiry 1_010 equals the soft age (loaded 1_000, TTL 10), so the
    // snapshot is stale from 1_010 and may serve roles until 1_030.
    let catalogue = JwksFixture::start(signed_catalogue("key-a", 1_000, 1_010));
    let clock = Arc::new(TestClock::at(1_000));
    let provider = provider_with_catalogue_config(&keys, &catalogue, clock.clone(), |config| {
        config.with_maximum_staleness(Duration::from_secs(20))
    })
    .unwrap();
    initialize(&provider).unwrap();
    refresh_catalogue(&provider).unwrap();
    let role_credential = token(
        "key-a",
        json!({
            "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
            "exp": 2_000, "authorization_roles": ["inventory-operator"]
        }),
    );
    let direct_only = token(
        "key-a",
        json!({
            "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
            "exp": 2_000, "scope": "profile.read"
        }),
    );

    catalogue.set_status(503);
    assert_eq!(provider.role_scope_refresh_failure_total(), 0);
    assert!(refresh(&provider).is_err());
    assert_eq!(provider.role_scope_refresh_failure_total(), 1);

    clock.set(1_029);
    assert_eq!(
        provider
            .authenticate_bearer(&role_credential)
            .unwrap()
            .scopes(),
        &["inventory.read", "inventory.write"],
        "within the maximum staleness the last verified snapshot still serves"
    );
    assert_eq!(provider.role_scope_stale_serve_total(), 1);
    assert_eq!(provider.role_scope_stale_refusal_total(), 0);

    clock.set(1_030);
    let refused = provider.authenticate_bearer(&role_credential).unwrap_err();
    assert_eq!(refused.kind(), AuthenticationErrorKind::Unavailable);
    assert_eq!(
        refused.detail(),
        "role-scope catalogue snapshot exceeded its maximum staleness"
    );
    assert_eq!(provider.role_scope_stale_refusal_total(), 1);
    assert_eq!(
        provider.role_scope_stale_serve_total(),
        1,
        "a refusal is not counted as a stale serve"
    );
    assert_eq!(
        provider.authenticate_bearer(&direct_only).unwrap().scopes(),
        &["profile.read"],
        "direct-scope-only credentials do not depend on the catalogue"
    );

    // A later successful refresh restores role expansion.
    catalogue.replace(signed_catalogue("key-a", 1_030, 1_100));
    catalogue.set_status(200);
    refresh_catalogue(&provider).unwrap();
    assert_eq!(
        provider
            .authenticate_bearer(&role_credential)
            .unwrap()
            .scopes(),
        &["inventory.read", "inventory.write"]
    );
    assert_eq!(provider.role_scope_stale_refusal_total(), 1);
}

#[cfg(feature = "auth-agql")]
#[test]
fn catalogue_staleness_follows_a_monotonic_deadline_not_the_wall_clock() {
    let keys = JwksFixture::start(jwks("key-a"));
    let catalogue = JwksFixture::start(signed_catalogue("key-a", 1_000, 1_010));
    let role_credential = token(
        "key-a",
        json!({
            "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
            "exp": 9_000, "authorization_roles": ["inventory-operator"]
        }),
    );
    let staleness_refused = |provider: &JwksAuthenticationProvider| {
        provider
            .authenticate_bearer(&role_credential)
            .is_err_and(|error| {
                error.detail() == "role-scope catalogue snapshot exceeded its maximum staleness"
            })
    };
    // Loaded at 1_000, stale at 1_010, refused from 1_030 on the monotonic clock.
    let fresh = || {
        let clock = Arc::new(TestClock::at(1_000));
        let provider = provider_with_catalogue_config(&keys, &catalogue, clock.clone(), |config| {
            config.with_maximum_staleness(Duration::from_secs(20))
        })
        .unwrap();
        initialize(&provider).unwrap();
        refresh_catalogue(&provider).unwrap();
        (clock, provider)
    };
    catalogue.set_status(200);

    // A refusal is not reopened by moving the wall clock back, as long as it
    // stays after the load time.
    let (clock, provider) = fresh();
    catalogue.set_status(503);
    clock.set(1_030);
    assert!(staleness_refused(&provider));
    clock.set_wall(1_005);
    assert!(
        staleness_refused(&provider),
        "a wall-clock rollback must not reopen the snapshot"
    );
    // Behind the load time it still fails closed, just as before.
    clock.set_wall(999);
    assert!(provider.authenticate_bearer(&role_credential).is_err());

    // Rolling the wall clock back before the cutoff does not extend it.
    catalogue.set_status(200);
    let (clock, provider) = fresh();
    catalogue.set_status(503);
    clock.set(1_020);
    clock.set_wall(1_001);
    provider.authenticate_bearer(&role_credential).unwrap();
    clock.advance_monotonic(Duration::from_secs(10));
    assert!(
        staleness_refused(&provider),
        "the cutoff stays 30 seconds of elapsed time after acceptance"
    );

    // A wall-clock jump forward neither ends nor extends the snapshot.
    catalogue.set_status(200);
    let (clock, provider) = fresh();
    catalogue.set_status(503);
    clock.set_wall(8_000);
    // Reload the keys at the new wall time so only the catalogue is in play.
    keys.set_status(200);
    initialize(&provider).unwrap();
    let principal = provider.authenticate_bearer(&role_credential).unwrap();
    assert_eq!(provider.role_scope_stale_serve_total(), 0, "not stale yet");
    assert_eq!(
        principal.authority_valid_until(),
        Some(clock.monotonic_now() + Duration::from_secs(30))
    );
    clock.advance_monotonic(Duration::from_secs(29));
    provider.authenticate_bearer(&role_credential).unwrap();
    clock.advance_monotonic(Duration::from_secs(1));
    assert!(staleness_refused(&provider));
}

#[cfg(feature = "auth-agql")]
#[test]
fn role_expansion_carries_its_snapshot_deadline_and_direct_scopes_do_not() {
    let keys = JwksFixture::start(jwks("key-a"));
    let catalogue = JwksFixture::start(signed_catalogue("key-a", 1_000, 1_100));
    let clock = Arc::new(TestClock::at(1_000));
    let provider = provider_with_catalogue_config(&keys, &catalogue, clock.clone(), |config| {
        config.with_maximum_staleness(Duration::from_secs(20))
    })
    .unwrap();
    initialize(&provider).unwrap();
    refresh_catalogue(&provider).unwrap();
    let role = provider
        .authenticate_bearer(&token(
            "key-a",
            json!({
                "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
                "exp": 9_000, "authorization_roles": ["inventory-operator"]
            }),
        ))
        .unwrap();
    // Soft TTL 10 s is earlier than the signed expiry, plus 20 s staleness.
    assert_eq!(
        role.authority_valid_until(),
        Some(clock.monotonic_now() + Duration::from_secs(30))
    );
    let direct = provider
        .authenticate_bearer(&token(
            "key-a",
            json!({
                "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
                "exp": 9_000, "scope": "profile.read"
            }),
        ))
        .unwrap();
    assert_eq!(direct.authority_valid_until(), None);
    assert_eq!(provider.monotonic_now(), clock.monotonic_now());
}

#[cfg(feature = "auth-agql")]
#[test]
fn each_accepted_catalogue_advances_the_authority_generation() {
    let keys = JwksFixture::start(jwks("key-a"));
    let catalogue = JwksFixture::start(signed_catalogue("key-a", 1_000, 1_100));
    let provider = provider_with_catalogue(&keys, &catalogue, Arc::new(TestClock::at(1_000)));
    assert_eq!(
        provider.authority_generation(),
        Some(0),
        "nothing accepted yet"
    );
    initialize(&provider).unwrap();
    let credential = token(
        "key-a",
        json!({
            "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
            "exp": 9_000, "authorization_roles": ["inventory-operator"]
        }),
    );
    let first = provider.authenticate_bearer(&credential).unwrap();
    assert_eq!(first.authority_generation(), Some(1));
    assert_eq!(provider.authority_generation(), Some(1));

    // An identical snapshot is a new generation with the same expansion.
    refresh_catalogue(&provider).unwrap();
    let same = provider.authenticate_bearer(&credential).unwrap();
    assert_eq!(same.authority_generation(), Some(2));
    assert_eq!(same.scopes(), first.scopes());

    // A refreshed catalogue without the role refuses its expansion, so a
    // transport that re-authenticates on the new generation sees the removal.
    catalogue.replace(signed_catalogue_with_role(
        "key-a",
        1_000,
        1_100,
        "other-role",
    ));
    refresh_catalogue(&provider).unwrap();
    assert_eq!(provider.authority_generation(), Some(3));
    assert_eq!(
        provider
            .authenticate_bearer(&credential)
            .unwrap_err()
            .kind(),
        AuthenticationErrorKind::Unavailable
    );
    // Direct-scope principals carry no generation.
    let direct = provider
        .authenticate_bearer(&token(
            "key-a",
            json!({
                "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
                "exp": 9_000, "scope": "profile.read"
            }),
        ))
        .unwrap();
    assert_eq!(direct.authority_generation(), None);
}

#[cfg(feature = "auth-agql")]
#[test]
fn role_catalogue_maximum_staleness_has_a_bounded_default() {
    let keys = JwksFixture::start(jwks("key-a"));
    let catalogue = JwksFixture::start(signed_catalogue("key-a", 1_000, 1_010));
    let default = RoleScopeCatalogueConfig::new(catalogue.url(), "role-catalogue-clients").unwrap();
    assert!(format!("{default:?}").contains("maximum_staleness: 900s"));
    let error = provider_with_catalogue_config(
        &keys,
        &catalogue,
        Arc::new(TestClock::at(1_000)),
        |config| config.with_maximum_staleness(Duration::from_secs(86_401)),
    )
    .unwrap_err();
    assert!(error.to_string().contains("maximum staleness"), "{error}");

    // The default serves a stale snapshot for 15 minutes past staleness only.
    let clock = Arc::new(TestClock::at(1_000));
    let provider = provider_with_catalogue(&keys, &catalogue, clock.clone());
    initialize(&provider).unwrap();
    refresh_catalogue(&provider).unwrap();
    catalogue.set_status(503);
    let role_credential = token(
        "key-a",
        json!({
            "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
            "exp": 5_000, "authorization_roles": ["inventory-operator"]
        }),
    );
    // Reload the keys so only the catalogue is stale.
    clock.set(1_010 + 899);
    initialize(&provider).unwrap();
    provider.authenticate_bearer(&role_credential).unwrap();
    clock.set(1_010 + 900);
    initialize(&provider).unwrap();
    assert_eq!(
        provider
            .authenticate_bearer(&role_credential)
            .unwrap_err()
            .detail(),
        "role-scope catalogue snapshot exceeded its maximum staleness"
    );

    // Zero refuses role expansion as soon as the snapshot is stale.
    let clock = Arc::new(TestClock::at(1_000));
    let strict = provider_with_catalogue_config(&keys, &catalogue, clock.clone(), |config| {
        config.with_maximum_staleness(Duration::ZERO)
    })
    .unwrap();
    catalogue.set_status(200);
    initialize(&strict).unwrap();
    refresh_catalogue(&strict).unwrap();
    clock.set(1_009);
    strict.authenticate_bearer(&role_credential).unwrap();
    clock.set(1_010);
    assert!(strict.authenticate_bearer(&role_credential).is_err());
    assert_eq!(strict.role_scope_stale_serve_total(), 0);
    assert_eq!(strict.role_scope_stale_refusal_total(), 1);
}

#[cfg(feature = "auth-agql")]
#[test]
fn forged_role_catalogue_does_not_block_startup_and_role_bearers_fail_closed() {
    let keys = JwksFixture::start(jwks("key-a"));
    let catalogue = JwksFixture::start(signed_catalogue("other-key", 1_000, 1_010));
    let provider = provider_with_catalogue(&keys, &catalogue, Arc::new(TestClock::at(1_000)));
    initialize(&provider).unwrap();
    assert_eq!(catalogue.requests.load(Ordering::Relaxed), 1);
    let role_credential = token(
        "key-a",
        json!({
            "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
            "exp": 1_100, "authorization_roles": ["inventory-operator"]
        }),
    );
    assert_eq!(
        provider
            .authenticate_bearer(&role_credential)
            .unwrap_err()
            .kind(),
        AuthenticationErrorKind::Unavailable
    );
}

/// Review finding on #784: the role catalogue's signature check refuses every
/// `crit` member, including `null`, which the JWT library reads as absent.
#[cfg(feature = "auth-agql")]
#[test]
fn role_catalogue_signature_with_any_crit_member_is_refused() {
    use base64::Engine as _;
    let encode = |text: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(text);
    let oversized = format!(r#","pad":"{}""#, "p".repeat(256 * 1024));
    for (crit, accepted) in [
        ("", true),
        (r#","crit":["exp"]"#, false),
        (r#","crit":[]"#, false),
        (r#","crit":null"#, false),
        // Over the protected-header cap.
        (oversized.as_str(), false),
    ] {
        // Re-sign the catalogue's own claims under a hand-written header.
        let mut envelope: JsonValue =
            serde_json::from_str(&signed_catalogue("key-a", 1_000, 1_010)).unwrap();
        let payload = envelope["signature"]
            .as_str()
            .unwrap()
            .split('.')
            .nth(1)
            .unwrap()
            .to_owned();
        let message = format!(
            "{}.{payload}",
            encode(&format!(
                r#"{{"typ":"JWT","alg":"RS256","kid":"key-a"{crit}}}"#
            ))
        );
        let signature = jsonwebtoken::crypto::sign(
            message.as_bytes(),
            &EncodingKey::from_rsa_pem(RSA_PRIVATE_KEY.as_bytes()).unwrap(),
            Algorithm::RS256,
        )
        .unwrap();
        envelope["signature"] = json!(format!("{message}.{signature}"));
        let keys = JwksFixture::start(jwks("key-a"));
        let catalogue = JwksFixture::start(envelope.to_string());
        let provider = provider_with_catalogue(&keys, &catalogue, Arc::new(TestClock::at(1_000)));
        initialize(&provider).unwrap();
        let refreshed = refresh_catalogue(&provider);
        if accepted {
            refreshed.unwrap();
        } else {
            assert_eq!(
                refreshed.unwrap_err().kind(),
                AuthenticationErrorKind::Unavailable,
                "{}",
                &crit[..crit.len().min(40)]
            );
        }
    }
}

#[cfg(feature = "auth-agql")]
#[test]
fn failed_first_catalogue_load_is_retried_on_demand() {
    let keys = JwksFixture::start(jwks("key-a"));
    let catalogue = JwksFixture::start(signed_catalogue("key-a", 1_000, 1_010));
    catalogue.set_status(503);
    let clock = Arc::new(TestClock::at(1_000));
    let provider = provider_with_catalogue(&keys, &catalogue, clock.clone());
    // The background retry ends with the runtime that ran this attempt, so
    // only the request below can ask again.
    initialize(&provider).unwrap();
    assert_eq!(catalogue.requests.load(Ordering::Relaxed), 1);
    catalogue.set_status(200);
    clock.set(1_001);

    let credential = token(
        "key-a",
        json!({
            "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
            "exp": 1_100, "authorization_roles": ["inventory-operator"]
        }),
    );
    let provider_for_request = provider.clone();
    let credential_for_request = credential.clone();
    let request_count = catalogue.requests.clone();
    let request_count_for_wait = request_count.clone();
    let first = ntex::rt::System::build()
        .name("requested-role-scope-fetch-test")
        .build(ntex::rt::DefaultRuntime)
        .block_on(async move {
            let result = provider_for_request.authenticate_bearer(&credential_for_request);
            settle_until("the role-scope catalogue refresh to finish", || {
                request_count_for_wait.load(Ordering::Relaxed) >= 2
                    && !provider_for_request
                        .role_scope_refresh_in_flight
                        .load(Ordering::Acquire)
            })
            .await;
            result
        });
    assert_eq!(
        first.unwrap_err().kind(),
        AuthenticationErrorKind::Unavailable
    );
    assert_eq!(request_count.load(Ordering::Relaxed), 2);
    assert_eq!(
        provider.authenticate_bearer(&credential).unwrap().scopes(),
        &["inventory.read", "inventory.write"]
    );
}

#[cfg(feature = "auth-agql")]
#[test]
fn failed_first_catalogue_load_observes_retry_backoff() {
    let keys = JwksFixture::start(jwks("key-a"));
    let catalogue = JwksFixture::start(signed_catalogue("key-a", 1_000, 1_010));
    catalogue.set_status(503);
    let clock = Arc::new(TestClock::at(1_000));
    let provider = provider_with_catalogue(&keys, &catalogue, clock.clone());
    initialize(&provider).unwrap();
    let credential = token(
        "key-a",
        json!({
            "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
            "exp": 1_100, "authorization_roles": ["inventory-operator"]
        }),
    );

    let provider_for_request = provider.clone();
    let credential_for_request = credential.clone();
    ntex::rt::System::build()
        .name("role-scope-backoff-test")
        .build(ntex::rt::DefaultRuntime)
        .block_on(async move {
            assert!(
                provider_for_request
                    .authenticate_bearer(&credential_for_request)
                    .is_err()
            );
            // A refresh sets this flag before the call returns, so the backoff
            // is observed without waiting for a request that must not happen.
            assert!(
                !provider_for_request
                    .role_scope_refresh_in_flight
                    .load(Ordering::Acquire)
            );
        });
    assert_eq!(catalogue.requests.load(Ordering::Relaxed), 1);

    catalogue.set_status(200);
    clock.set(1_001);
    let provider_for_request = provider.clone();
    let credential_for_request = credential.clone();
    let request_count = catalogue.requests.clone();
    ntex::rt::System::build()
        .name("role-scope-backoff-retry-test")
        .build(ntex::rt::DefaultRuntime)
        .block_on(async move {
            assert!(
                provider_for_request
                    .authenticate_bearer(&credential_for_request)
                    .is_err()
            );
            settle_until("the role-scope catalogue refresh to finish", || {
                request_count.load(Ordering::Relaxed) >= 2
                    && !provider_for_request
                        .role_scope_refresh_in_flight
                        .load(Ordering::Acquire)
            })
            .await;
        });
    assert_eq!(catalogue.requests.load(Ordering::Relaxed), 2);
    assert_eq!(
        provider.authenticate_bearer(&credential).unwrap().scopes(),
        &["inventory.read", "inventory.write"]
    );
}

#[cfg(feature = "auth-agql")]
#[test]
fn application_roles_do_not_require_or_feed_catalogue_expansion() {
    let keys = JwksFixture::start(jwks("key-a"));
    let provider = provider(
        &keys,
        Arc::new(TestClock::at(1_000)),
        LegacyScopeClaims::Reject,
    );
    initialize(&provider).unwrap();
    let application_role = token(
        "key-a",
        json!({
            "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
            "exp": 1_100, "scope": "profile.read", "roles": ["application-admin"]
        }),
    );
    assert_eq!(
        provider
            .authenticate_bearer(&application_role)
            .unwrap()
            .scopes(),
        &["profile.read"]
    );

    let authorization_role = token(
        "key-a",
        json!({
            "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
            "exp": 1_100, "scope": "profile.read",
            "authorization_roles": ["inventory-operator"]
        }),
    );
    assert_eq!(
        provider
            .authenticate_bearer(&authorization_role)
            .unwrap_err()
            .kind(),
        AuthenticationErrorKind::Unavailable
    );
}

#[cfg(feature = "auth-agql")]
#[test]
fn unknown_authorization_role_fails_instead_of_dropping_inherited_scopes() {
    let keys = JwksFixture::start(jwks("key-a"));
    let catalogue = JwksFixture::start(signed_catalogue("key-a", 1_000, 1_010));
    let provider = provider_with_catalogue(&keys, &catalogue, Arc::new(TestClock::at(1_000)));
    initialize(&provider).unwrap();
    catalogue.replace(signed_catalogue_with_role(
        "key-a",
        1_000,
        1_010,
        "replacement-role",
    ));
    let credential = token(
        "key-a",
        json!({
            "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
            "exp": 1_100, "scope": "profile.read",
            "authorization_roles": ["replacement-role"]
        }),
    );
    let provider_for_request = provider.clone();
    let credential_for_request = credential.clone();
    let request_count = catalogue.requests.clone();
    let request_count_for_wait = request_count.clone();
    let request_result = ntex::rt::System::build()
        .name("role-scope-refresh-request-test")
        .build(ntex::rt::DefaultRuntime)
        .block_on(async move {
            let result = provider_for_request.authenticate_bearer(&credential_for_request);
            settle_until("the role-scope catalogue refresh to finish", || {
                request_count_for_wait.load(Ordering::Relaxed) >= 2
                    && !provider_for_request
                        .role_scope_refresh_in_flight
                        .load(Ordering::Acquire)
            })
            .await;
            result
        });
    assert_eq!(
        request_result.unwrap_err().kind(),
        AuthenticationErrorKind::Unavailable
    );
    assert!(request_count.load(Ordering::Relaxed) >= 2);

    assert_eq!(
        provider.authenticate_bearer(&credential).unwrap().scopes(),
        &["inventory.read", "inventory.write", "profile.read"]
    );
}

#[cfg(feature = "auth-agql")]
#[test]
fn complete_signed_catalogue_over_one_mib_is_verified_with_finite_body_limits() {
    let keys = JwksFixture::start(jwks("key-a"));
    let scopes = (0..128)
        .map(|index| format!("catalogue.resources.{index:03}.authorization.read"))
        .collect::<Vec<_>>();
    let catalogue = RoleScopeCatalogue::new(
        "large-revision",
        scopes.iter().cloned().map(RoleScopeDefinition::new),
        (0..128).map(|index| {
            RoleScopeGrant::new(
                format!("role-{index:03}"),
                format!("Role {index:03}"),
                scopes.clone(),
            )
        }),
    );
    let claims = RoleScopeCatalogueClaims::new(
        catalogue.clone(),
        "https://issuer.test",
        "role-catalogue-clients",
        1_000,
        1_100,
    );
    let envelope = SignedRoleScopeCatalogue::new(
        catalogue,
        token("key-a", serde_json::to_value(claims).unwrap()),
    );
    envelope.validate_structure().unwrap();
    let body = serde_json::to_string(&envelope).unwrap();
    assert!(body.len() > 1024 * 1024, "{} bytes", body.len());
    assert!(body.len() < DEFAULT_MAX_ROLE_SCOPE_CATALOGUE_BYTES);
    let remote = JwksFixture::start(body.clone());
    let provider = provider_with_catalogue(&keys, &remote, Arc::new(TestClock::at(1_000)));
    initialize(&provider).unwrap();
    refresh_catalogue(&provider).unwrap();
    let credential = token(
        "key-a",
        json!({
            "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
            "exp": 1_100, "authorization_roles": ["role-127"]
        }),
    );
    assert_eq!(
        provider.authenticate_bearer(&credential).unwrap().scopes(),
        scopes.as_slice()
    );

    // An explicitly smaller host transport bound remains authoritative.
    let mut limited_config = provider.config.clone();
    limited_config
        .role_scope_catalogue
        .as_mut()
        .unwrap()
        .max_body_bytes = 1024 * 1024;
    let limited = JwksAuthenticationProvider::new(limited_config).unwrap();
    initialize(&limited).unwrap();
    assert_eq!(
        refresh_catalogue(&limited).unwrap_err().kind(),
        AuthenticationErrorKind::Unavailable
    );
    assert!(limited.authenticate_bearer(&credential).is_err());

    // Valid trailing JSON whitespace cannot bypass the finite default transport cap.
    let mut oversized = body;
    oversized.extend(std::iter::repeat_n(
        ' ',
        DEFAULT_MAX_ROLE_SCOPE_CATALOGUE_BYTES + 1 - oversized.len(),
    ));
    remote.replace(oversized);
    let over = provider_with_catalogue(&keys, &remote, Arc::new(TestClock::at(1_000)));
    initialize(&over).unwrap();
    assert_eq!(
        refresh_catalogue(&over).unwrap_err().kind(),
        AuthenticationErrorKind::Unavailable
    );
    assert!(over.authenticate_bearer(&credential).is_err());

    // A large structurally legal document still needs the genuine bound signature.
    let mut forged = envelope;
    forged.catalogue.roles[0].name = "Tampered metadata".into();
    remote.replace(serde_json::to_string(&forged).unwrap());
    let invalid = provider_with_catalogue(&keys, &remote, Arc::new(TestClock::at(1_000)));
    initialize(&invalid).unwrap();
    assert_eq!(
        refresh_catalogue(&invalid).unwrap_err().kind(),
        AuthenticationErrorKind::Unavailable
    );
    assert!(invalid.authenticate_bearer(&credential).is_err());
}

fn rsa_jwk(kid: &str) -> JsonValue {
    serde_json::from_str::<JsonValue>(&jwks(kid)).unwrap()["keys"][0].clone()
}

/// Upper bound for a wait on an observable condition. It only bounds a hang;
/// passing tests return as soon as the condition holds.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(10);

/// Polls `condition` inside the current runtime, yielding to background
/// tasks between checks, and fails once [`SETTLE_TIMEOUT`] passes.
async fn settle_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + SETTLE_TIMEOUT;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        hive_router::tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

/// Authenticates inside a runtime and waits for any background JWKS refresh
/// it started to finish. The refresh flag is set before `authenticate_bearer`
/// returns and cleared when the task ends, after it publishes its keys.
fn authenticate_then_settle(
    provider: &JwksAuthenticationProvider,
    token: &str,
) -> Result<AuthenticatedPrincipal, AuthenticationError> {
    let provider = provider.clone();
    let token = token.to_owned();
    ntex::rt::System::build()
        .name("jwks-unknown-key-test")
        .build(ntex::rt::DefaultRuntime)
        .block_on(async move {
            let result = provider.authenticate_bearer(&token);
            settle_until("the unknown-key JWKS refresh to finish", || {
                !provider.key_refresh_in_flight.load(Ordering::Acquire)
            })
            .await;
            result
        })
}

#[test]
fn jwks_document_with_unusable_keys_keeps_its_usable_rs256_keys() {
    let mut encryption = rsa_jwk("encryption-key");
    encryption["use"] = json!("enc");
    let mut without_id = rsa_jwk("unused");
    without_id.as_object_mut().unwrap().remove("kid");
    let document = json!({
        "keys": [
            // RFC 7517 appendix A.1 elliptic-curve public key.
            {
                "kty": "EC", "crv": "P-256", "use": "sig", "kid": "ec-key",
                "x": "MKBCTNIcKUSDii11ySs3526iDZ8AiTo7Tu6KPAqv7D4",
                "y": "4Etl6SRW2YiLUrN5vfvVHuhp7x8PxltmWWlbbM4IFyM"
            },
            encryption,
            without_id,
            { "kty": "future-key-type", "kid": "future-key" },
            rsa_jwk("key-a"),
        ]
    });
    let fixture = JwksFixture::start(document.to_string());
    let clock = Arc::new(TestClock::at(1_000));
    let provider = provider(&fixture, clock, LegacyScopeClaims::Reject);
    initialize(&provider).unwrap();
    provider
        .authenticate_bearer(&token("key-a", claims(1_100)))
        .unwrap();
    assert_eq!(
        provider
            .authenticate_bearer(&token("encryption-key", claims(1_100)))
            .unwrap_err()
            .kind(),
        AuthenticationErrorKind::InvalidCredential
    );

    // A document with no usable key still fails closed, preserving the
    // previous complete key set.
    fixture.replace(
        json!({"keys": [{
            "kty": "EC", "crv": "P-256", "kid": "ec-key",
            "x": "MKBCTNIcKUSDii11ySs3526iDZ8AiTo7Tu6KPAqv7D4",
            "y": "4Etl6SRW2YiLUrN5vfvVHuhp7x8PxltmWWlbbM4IFyM"
        }]})
        .to_string(),
    );
    assert_eq!(
        refresh(&provider).unwrap_err().kind(),
        AuthenticationErrorKind::Unavailable
    );
    provider
        .authenticate_bearer(&token("key-a", claims(1_100)))
        .unwrap();

    // Two usable keys under one ID stay ambiguous and fail closed.
    fixture.replace(json!({"keys": [rsa_jwk("key-a"), rsa_jwk("key-a")]}).to_string());
    assert_eq!(
        refresh(&provider).unwrap_err().kind(),
        AuthenticationErrorKind::Unavailable
    );
}

fn rfc9964_akp_jwk(kid: &str) -> JsonValue {
    // Representative RFC 9964 ML-DSA-65 public AKP key (~2.6 KiB base64url `pub`).
    json!({
        "kty": "AKP",
        "alg": "ML-DSA-65",
        "use": "sig",
        "kid": kid,
        "pub": "A".repeat(2_603),
    })
}

#[test]
fn mixed_jwks_with_rfc9964_akp_keeps_rs256_usable_and_akp_only_fails_closed() {
    let mixed = json!({
        "keys": [
            rsa_jwk("rsa-key-1"),
            rfc9964_akp_jwk("mldsa-key-1"),
        ]
    });
    let fixture = JwksFixture::start(mixed.to_string());
    let clock = Arc::new(TestClock::at(1_000));
    let provider = provider(&fixture, clock, LegacyScopeClaims::Reject);
    initialize(&provider).unwrap();

    // RS256 bearer verification keeps working when an AKP rotation key is present.
    let principal = provider
        .authenticate_bearer(&token("rsa-key-1", claims(1_100)))
        .unwrap();
    assert_eq!(principal.subject(), "user-7");

    // An AKP-only JWKS fails closed and preserves the previous key set.
    fixture.replace(json!({"keys": [rfc9964_akp_jwk("mldsa-key-1")]}).to_string());
    assert_eq!(
        refresh(&provider).unwrap_err().kind(),
        AuthenticationErrorKind::Unavailable
    );
    assert_eq!(
        provider
            .authenticate_bearer(&token("rsa-key-1", claims(1_100)))
            .unwrap()
            .subject(),
        "user-7"
    );
}

#[test]
fn mixed_jwks_fails_closed_on_akp_priv_leak_oct_malformed_rsa_and_blank_or_colliding_kid() {
    let fixture = JwksFixture::start(jwks("rsa-key-1"));
    let clock = Arc::new(TestClock::at(1_000));
    let provider = provider(&fixture, clock, LegacyScopeClaims::Reject);
    initialize(&provider).unwrap();

    let mut akp_with_priv = rfc9964_akp_jwk("mldsa-priv");
    akp_with_priv["priv"] = json!("B".repeat(64));

    let mut akp_with_null_priv = rfc9964_akp_jwk("mldsa-null-priv");
    akp_with_null_priv["priv"] = JsonValue::Null;

    let mut akp_without_pub = rfc9964_akp_jwk("mldsa-no-pub");
    akp_without_pub.as_object_mut().unwrap().remove("pub");

    let mut rsa_with_private_d = rsa_jwk("rsa-priv");
    rsa_with_private_d["d"] = json!("secret-exponent");

    let mut rsa_blank_kid = rsa_jwk("rsa-blank");
    rsa_blank_kid["kid"] = json!("   ");

    let invalid_documents = [
        (
            "AKP key carrying priv",
            json!({"keys": [rsa_jwk("rsa-key-1"), akp_with_priv]}),
        ),
        (
            "AKP key carrying null priv",
            json!({"keys": [rsa_jwk("rsa-key-1"), akp_with_null_priv]}),
        ),
        (
            "AKP key missing pub",
            json!({"keys": [rsa_jwk("rsa-key-1"), akp_without_pub]}),
        ),
        (
            "symmetric oct key beside RSA",
            json!({"keys": [rsa_jwk("rsa-key-1"), {"kty": "oct", "kid": "sym-1", "k": "c2VjcmV0"}]}),
        ),
        (
            "malformed RSA key missing modulus",
            json!({"keys": [rsa_jwk("rsa-key-1"), {"kty": "RSA", "kid": "bad-rsa", "e": "AQAB"}]}),
        ),
        (
            "malformed RSA key with short modulus",
            json!({"keys": [rsa_jwk("rsa-key-1"), {"kty": "RSA", "kid": "tiny-rsa", "n": "sXch", "e": "AQAB"}]}),
        ),
        (
            "RSA key carrying private component d",
            json!({"keys": [rsa_jwk("rsa-key-1"), rsa_with_private_d]}),
        ),
        (
            "blank whitespace kid",
            json!({"keys": [rsa_jwk("rsa-key-1"), rsa_blank_kid]}),
        ),
        (
            "AKP key colliding on kid with RSA key",
            json!({"keys": [rsa_jwk("rsa-key-1"), rfc9964_akp_jwk("rsa-key-1")]}),
        ),
    ];

    for (label, document) in invalid_documents {
        fixture.replace(document.to_string());
        assert_eq!(
            refresh(&provider).unwrap_err().kind(),
            AuthenticationErrorKind::Unavailable,
            "expected fail-closed refresh for {label}"
        );
    }

    // The previous verified key set remains intact after every failed refresh.
    assert_eq!(
        provider
            .authenticate_bearer(&token("rsa-key-1", claims(1_100)))
            .unwrap()
            .subject(),
        "user-7"
    );
}

#[test]
fn mixed_jwks_skips_non_signing_keys_with_short_modulus_blank_kid_or_encryption_alg() {
    let mut enc_blank_kid = rsa_jwk("enc-blank");
    enc_blank_kid["use"] = json!("enc");
    enc_blank_kid["kid"] = json!("   ");

    let mut enc_oaep_no_use = rsa_jwk("enc-oaep");
    enc_oaep_no_use.as_object_mut().unwrap().remove("use");
    enc_oaep_no_use["alg"] = json!("RSA-OAEP-256");

    let enc_short_modulus = json!({
        "kty": "RSA",
        "use": "enc",
        "kid": "enc-short",
        "n": "sXch",
        "e": "AQAB",
    });

    // Each non-signing entry beside a valid RS256 signing key must be skipped
    // rather than failing the whole JWKS document (#486 availability guarantee).
    let accepted_documents = [
        (
            "RSA use:enc with short (<2048-bit) modulus",
            json!({"keys": [rsa_jwk("rsa-key-1"), enc_short_modulus.clone()]}),
        ),
        (
            "RSA use:enc with blank kid",
            json!({"keys": [rsa_jwk("rsa-key-1"), enc_blank_kid.clone()]}),
        ),
        (
            "RSA with alg:RSA-OAEP-256 and no use",
            json!({"keys": [rsa_jwk("rsa-key-1"), enc_oaep_no_use.clone()]}),
        ),
        (
            "all three non-signing encryption entries combined",
            json!({
                "keys": [
                    enc_short_modulus,
                    enc_blank_kid,
                    enc_oaep_no_use,
                    rsa_jwk("rsa-key-1"),
                ]
            }),
        ),
    ];

    let fixture = JwksFixture::start(jwks("rsa-key-1"));
    let clock = Arc::new(TestClock::at(1_000));
    let provider = provider(&fixture, clock, LegacyScopeClaims::Reject);
    initialize(&provider).unwrap();

    for (label, document) in accepted_documents {
        fixture.replace(document.to_string());
        refresh(&provider)
            .unwrap_or_else(|error| panic!("expected refresh to accept {label}, got {error:?}"));
        assert_eq!(
            provider
                .authenticate_bearer(&token("rsa-key-1", claims(1_100)))
                .unwrap()
                .subject(),
            "user-7",
            "RS256 key must remain usable with {label}"
        );
    }

    // Security invariants remain hard fail-closed even on non-signing entries,
    // and explicit signing keys (`use: "sig"`) declaring an encryption `alg`
    // are still refused.
    let mut enc_with_private_d = rsa_jwk("enc-priv-d");
    enc_with_private_d["use"] = json!("enc");
    enc_with_private_d["d"] = json!("secret-exponent");

    let mut enc_with_private_p = rsa_jwk("enc-priv-p");
    enc_with_private_p["use"] = json!("enc");
    enc_with_private_p["p"] = json!("secret-prime");

    let mut sig_with_oaep = rsa_jwk("sig-oaep");
    sig_with_oaep["use"] = json!("sig");
    sig_with_oaep["alg"] = json!("RSA-OAEP-256");

    let refused_documents = [
        (
            "RSA use:enc leaking private component d",
            json!({"keys": [rsa_jwk("rsa-key-1"), enc_with_private_d]}),
        ),
        (
            "RSA use:enc leaking private component p",
            json!({"keys": [rsa_jwk("rsa-key-1"), enc_with_private_p]}),
        ),
        (
            "symmetric oct key with use:enc",
            json!({"keys": [rsa_jwk("rsa-key-1"), {"kty": "oct", "use": "enc", "kid": "sym-enc", "k": "c2VjcmV0"}]}),
        ),
        (
            "HMAC alg on use:enc key",
            json!({"keys": [rsa_jwk("rsa-key-1"), {"kty": "RSA", "use": "enc", "alg": "HS256", "kid": "hs-enc"}]}),
        ),
        (
            "RSA use:sig declaring encryption alg RSA-OAEP-256",
            json!({"keys": [rsa_jwk("rsa-key-1"), sig_with_oaep]}),
        ),
    ];

    for (label, document) in refused_documents {
        fixture.replace(document.to_string());
        assert_eq!(
            refresh(&provider).unwrap_err().kind(),
            AuthenticationErrorKind::Unavailable,
            "expected fail-closed refresh for {label}"
        );
    }

    assert_eq!(
        provider
            .authenticate_bearer(&token("rsa-key-1", claims(1_100)))
            .unwrap()
            .subject(),
        "user-7"
    );
}

#[test]
fn mixed_jwks_enforces_kid_collision_and_incompatible_alg_across_all_unknown_key_types() {
    let fixture = JwksFixture::start(jwks("rsa-key-1"));
    let clock = Arc::new(TestClock::at(1_000));
    let provider = provider(&fixture, clock, LegacyScopeClaims::Reject);
    initialize(&provider).unwrap();

    let mut akp_with_rsa_oaep = rfc9964_akp_jwk("akp-oaep");
    akp_with_rsa_oaep["alg"] = json!("RSA-OAEP");

    let mut akp_no_use_with_rsa_oaep = rfc9964_akp_jwk("akp-oaep-no-use");
    akp_no_use_with_rsa_oaep
        .as_object_mut()
        .unwrap()
        .remove("use");
    akp_no_use_with_rsa_oaep["alg"] = json!("RSA-OAEP");

    let invalid_documents = [
        (
            "unknown kty FOO colliding on kid with RSA key (RSA first)",
            json!({"keys": [rsa_jwk("rsa-key-1"), {"kty": "FOO", "kid": "rsa-key-1"}]}),
        ),
        (
            "unknown kty FOO colliding on kid with RSA key (FOO first)",
            json!({"keys": [{"kty": "FOO", "kid": "rsa-key-1"}, rsa_jwk("rsa-key-1")]}),
        ),
        (
            "unknown kty FOO declaring classical alg RS256",
            json!({"keys": [rsa_jwk("rsa-key-1"), {"kty": "FOO", "alg": "RS256"}]}),
        ),
        (
            "AKP key with use:sig declaring encryption alg RSA-OAEP",
            json!({"keys": [rsa_jwk("rsa-key-1"), akp_with_rsa_oaep]}),
        ),
        (
            "AKP key without use declaring encryption alg RSA-OAEP",
            json!({"keys": [rsa_jwk("rsa-key-1"), akp_no_use_with_rsa_oaep]}),
        ),
        (
            "non-object entry in keys array",
            json!({"keys": [rsa_jwk("rsa-key-1"), "junk"]}),
        ),
        (
            "entry missing kty",
            json!({"keys": [rsa_jwk("rsa-key-1"), {"kid": "missing-kty"}]}),
        ),
    ];

    for (label, document) in invalid_documents {
        fixture.replace(document.to_string());
        assert_eq!(
            refresh(&provider).unwrap_err().kind(),
            AuthenticationErrorKind::Unavailable,
            "expected fail-closed refresh for {label}"
        );
    }

    assert_eq!(
        provider
            .authenticate_bearer(&token("rsa-key-1", claims(1_100)))
            .unwrap()
            .subject(),
        "user-7"
    );
}

#[test]
fn unknown_key_id_requests_a_rate_limited_jwks_refresh() {
    let fixture = JwksFixture::start(jwks("key-a"));
    let clock = Arc::new(TestClock::at(2_000));
    let config =
        JwksAuthenticationConfig::new(fixture.url(), "https://issuer.test", ["graphql-router"])
            .unwrap()
            .with_cache_ttl(Duration::from_secs(600))
            .with_refresh_interval(Duration::from_secs(300))
            .with_clock(clock.clone())
            .allow_insecure_loopback_http_for_development(true);
    let provider = JwksAuthenticationProvider::new(config).unwrap();
    initialize(&provider).unwrap();
    assert_eq!(fixture.requests.load(Ordering::Relaxed), 1);

    // The issuer rotates before the scheduled refresh. The first bearer that
    // names the new key is refused, and asks for one background refresh.
    fixture.replace(json!({"keys": [rsa_jwk("key-a"), rsa_jwk("key-b")]}).to_string());
    let rotated = token("key-b", claims(3_000));
    assert_eq!(
        authenticate_then_settle(&provider, &rotated)
            .unwrap_err()
            .kind(),
        AuthenticationErrorKind::InvalidCredential
    );
    assert_eq!(fixture.requests.load(Ordering::Relaxed), 2);
    provider.authenticate_bearer(&rotated).unwrap();

    // Unknown IDs inside the cooldown do not reach the issuer again.
    let forged = token("forged-key", claims(3_000));
    for _ in 0..3 {
        assert_eq!(
            authenticate_then_settle(&provider, &forged)
                .unwrap_err()
                .kind(),
            AuthenticationErrorKind::InvalidCredential
        );
    }
    assert_eq!(fixture.requests.load(Ordering::Relaxed), 2);

    // After the default 30-second cooldown one more unknown ID may refresh.
    clock.set(2_030);
    assert!(authenticate_then_settle(&provider, &forged).is_err());
    assert_eq!(fixture.requests.load(Ordering::Relaxed), 3);
}

#[test]
fn unknown_key_refresh_cooldown_is_bounded_and_overflow_is_never_due() {
    let config = |cooldown: Duration| {
        JwksAuthenticationConfig::new("https://issuer.test/jwks", "https://issuer.test", ["api"])
            .unwrap()
            .with_unknown_key_refresh_cooldown(cooldown)
    };
    for cooldown in [
        Duration::ZERO,
        MAX_UNKNOWN_KEY_REFRESH_COOLDOWN + Duration::from_secs(1),
    ] {
        assert!(JwksAuthenticationProvider::new(config(cooldown)).is_err());
    }
    JwksAuthenticationProvider::new(config(MAX_UNKNOWN_KEY_REFRESH_COOLDOWN)).unwrap();

    // A previous refresh so late that adding the cooldown overflows is not
    // treated as "due"; overflow must never lift the rate limit.
    let fixture = JwksFixture::start(jwks("key-a"));
    let clock = Arc::new(TestClock::at(2_000));
    let provider = JwksAuthenticationProvider::new(
        JwksAuthenticationConfig::new(fixture.url(), "https://issuer.test", ["graphql-router"])
            .unwrap()
            .with_cache_ttl(Duration::from_secs(600))
            .with_refresh_interval(Duration::from_secs(300))
            .with_unknown_key_refresh_cooldown(MAX_UNKNOWN_KEY_REFRESH_COOLDOWN)
            .with_clock(clock)
            .allow_insecure_loopback_http_for_development(true),
    )
    .unwrap();
    initialize(&provider).unwrap();
    *provider.last_unknown_key_refresh.write().unwrap() =
        SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(i64::MAX as u64 - 60));
    let forged = token("forged-key", claims(3_000));
    assert!(authenticate_then_settle(&provider, &forged).is_err());
    assert_eq!(fixture.requests.load(Ordering::Relaxed), 1);
}

#[test]
fn a_slow_older_jwks_fetch_never_replaces_a_newer_key_set() {
    let fixture = JwksFixture::start(jwks("key-a"));
    let clock = Arc::new(TestClock::at(2_000));
    let provider = provider(&fixture, clock, LegacyScopeClaims::Reject);
    initialize(&provider).unwrap();

    // The first refresh is answered slowly with the key set current when it
    // arrived; a second refresh starts while it is still in flight.
    fixture.replace(jwks("key-old"));
    fixture.hold_next_response();
    let slow = provider.clone();
    let first = thread::spawn(move || refresh(&slow));
    let deadline = Instant::now() + SETTLE_TIMEOUT;
    while fixture.requests.load(Ordering::Relaxed) < 2 {
        assert!(
            Instant::now() < deadline,
            "the slow JWKS fetch never arrived"
        );
        thread::sleep(Duration::from_millis(2));
    }
    fixture.replace(jwks("key-new"));
    let newer = provider.clone();
    let second = thread::spawn(move || refresh(&newer));
    // Kept on purpose: the second refresh queues behind the first without a
    // visible signal. Without serialisation it would commit in this window and
    // the older answer, released next, would then overwrite it.
    thread::sleep(Duration::from_millis(400));
    fixture.release_held_response();
    first.join().unwrap().unwrap();
    second.join().unwrap().unwrap();

    provider
        .authenticate_bearer(&token("key-new", claims(3_000)))
        .unwrap();
    assert_eq!(
        provider
            .authenticate_bearer(&token("key-old", claims(3_000)))
            .unwrap_err()
            .kind(),
        AuthenticationErrorKind::InvalidCredential
    );
}

#[test]
fn a_dropped_unknown_key_refresh_task_clears_its_in_flight_flag() {
    let fixture = JwksFixture::start(jwks("key-a"));
    let clock = Arc::new(TestClock::at(2_000));
    let provider = provider(&fixture, clock, LegacyScopeClaims::Reject);
    initialize(&provider).unwrap();

    // Never released while the runtime runs: the fixture's drop releases it.
    fixture.hold_next_response();
    let in_runtime = provider.clone();
    ntex::rt::System::build()
        .name("jwks-dropped-refresh-test")
        .build(ntex::rt::DefaultRuntime)
        .block_on(async move {
            assert!(
                in_runtime
                    .authenticate_bearer(&token("unknown", claims(3_000)))
                    .is_err()
            );
            assert!(in_runtime.key_refresh_in_flight.load(Ordering::Acquire));
        });
    // The runtime ended with the refresh task still waiting on its fetch.
    assert!(!provider.key_refresh_in_flight.load(Ordering::Acquire));
}

#[test]
fn jwks_key_rotation_advances_verification_generation() {
    let fixture = JwksFixture::start(jwks("key-a"));
    let clock = Arc::new(TestClock::at(2_000));
    let provider = provider(&fixture, clock, LegacyScopeClaims::Reject);
    // No key set is loaded yet, so there is no generation to verify against.
    assert_eq!(provider.verification_generation(), None);
    initialize(&provider).unwrap();
    assert_eq!(provider.verification_generation(), Some(1));

    // Refreshing an unchanged key set keeps the verification generation stable.
    refresh(&provider).unwrap();
    assert_eq!(provider.verification_generation(), Some(1));

    let credential = token("key-a", claims(3_000));
    assert!(provider.authenticate_bearer(&credential).is_ok());

    // Rotating to a new key set advances verification_generation and revokes
    // credentials signed by the removed key.
    fixture.replace(jwks("key-b"));
    refresh(&provider).unwrap();
    assert_eq!(provider.verification_generation(), Some(2));
    assert_eq!(
        provider
            .authenticate_bearer(&credential)
            .unwrap_err()
            .kind(),
        AuthenticationErrorKind::InvalidCredential
    );
}

#[test]
fn jwks_stale_cache_signals_verification_recheck() {
    let fixture = JwksFixture::start(jwks("key-a"));
    let clock = Arc::new(TestClock::at(2_000));
    let provider = provider(&fixture, clock.clone(), LegacyScopeClaims::Reject);
    initialize(&provider).unwrap();
    assert_eq!(provider.verification_generation(), Some(1));

    let credential = token("key-a", claims(3_000));
    assert!(provider.authenticate_bearer(&credential).is_ok());

    // Reaching cache_ttl without a successful refresh makes the key set
    // stale: verification_generation signals a re-check and authentication fails
    // closed as unavailable until a refresh succeeds.
    clock.set(2_009);
    assert_eq!(provider.verification_generation(), Some(1));
    clock.set(2_010);
    assert_eq!(provider.verification_generation(), None);
    assert_eq!(
        provider
            .authenticate_bearer(&credential)
            .unwrap_err()
            .kind(),
        AuthenticationErrorKind::Unavailable
    );

    // A successful refresh with the same key set restores the generation.
    refresh(&provider).unwrap();
    assert_eq!(provider.verification_generation(), Some(1));
    assert!(provider.authenticate_bearer(&credential).is_ok());
}

#[test]
fn jwks_authentication_reports_the_generation_whose_key_verified_it() {
    let fixture = JwksFixture::start(jwks("key-a"));
    let clock = Arc::new(TestClock::at(2_000));
    let provider = provider(&fixture, clock.clone(), LegacyScopeClaims::Reject);
    let first = token("key-a", claims(3_000));
    // Nothing is loaded yet, so nothing can be verified or recorded.
    assert_eq!(
        provider
            .authenticate_bearer_with_generation(&first)
            .unwrap_err()
            .kind(),
        AuthenticationErrorKind::Unavailable
    );
    initialize(&provider).unwrap();
    assert_eq!(
        provider
            .authenticate_bearer_with_generation(&first)
            .unwrap()
            .1,
        Some(1)
    );

    // A credential verified by the rotated key set reports its generation.
    fixture.replace(jwks("key-b"));
    refresh(&provider).unwrap();
    let second = token("key-b", claims(3_000));
    assert_eq!(
        provider
            .authenticate_bearer_with_generation(&second)
            .unwrap()
            .1,
        Some(2)
    );

    // A stale key set verifies nothing; a same-key refresh restores it.
    clock.set(2_010);
    assert_eq!(
        provider
            .authenticate_bearer_with_generation(&second)
            .unwrap_err()
            .kind(),
        AuthenticationErrorKind::Unavailable
    );
    refresh(&provider).unwrap();
    assert_eq!(
        provider
            .authenticate_bearer_with_generation(&second)
            .unwrap()
            .1,
        Some(2)
    );
}

#[cfg(feature = "auth-agql")]
#[test]
fn transient_jwks_failure_still_refreshes_role_scope_catalogue() {
    let keys = JwksFixture::start(jwks("key-a"));
    let catalogue = JwksFixture::start(signed_catalogue_with_role(
        "key-a",
        1_000,
        1_060,
        "inventory-operator",
    ));
    let clock = Arc::new(TestClock::at(1_000));
    let provider = provider_with_catalogue(&keys, &catalogue, clock.clone());
    initialize(&provider).unwrap();
    refresh_catalogue(&provider).unwrap();

    let updated_role = token(
        "key-a",
        json!({
            "sub": "user-7",
            "iss": "https://issuer.test",
            "aud": ["graphql-router"],
            "exp": 2_000,
            "nbf": 900,
            "authorization_roles": ["inventory-auditor"]
        }),
    );
    // Under the initial catalogue, `inventory-auditor` is not defined yet.
    assert!(
        provider.authenticate_bearer(&updated_role).is_err(),
        "unknown role must not expand under the initial catalogue"
    );

    // JWKS fails transiently while the role-scope catalogue publishes a new revision
    // signed by the cached key.
    keys.set_status(500);
    catalogue.replace(signed_catalogue_with_role(
        "key-a",
        1_005,
        1_065,
        "inventory-auditor",
    ));
    clock.set(1_005);

    let err = refresh(&provider).expect_err("JWKS error must still be reported");
    assert_eq!(err.kind(), AuthenticationErrorKind::Unavailable);
    assert_eq!(
        provider
            .authenticate_bearer(&updated_role)
            .unwrap()
            .scopes(),
        &["inventory.read", "inventory.write"],
        "role-scope catalogue must refresh even when JWKS refresh fails transiently"
    );
}

#[test]
fn single_pass_protected_header_validation_rejects_crit_duplicates_and_oversized() {
    use base64::Engine as _;
    let encode_header = |raw: &str| {
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw.as_bytes());
        format!("{encoded}.payload.sig")
    };

    let ok = parse_protected_header(&encode_header(r#"{"alg":"RS256","kid":"k1","typ":"JWT"}"#))
        .expect("valid RS256 header");
    assert_eq!(ok.alg, JwsAlgorithm::Rs256);
    assert_eq!(ok.kid.as_deref(), Some("k1"));

    let ok_pq = parse_protected_header(&encode_header(
        r#"{"alg":"ML-DSA-65","kid":"pq1","typ":"JWT"}"#,
    ))
    .expect("valid ML-DSA-65 header");
    assert_eq!(ok_pq.alg, JwsAlgorithm::MlDsa65);
    assert_eq!(ok_pq.kid.as_deref(), Some("pq1"));

    for rejected in [
        r#"{"alg":"RS256","kid":"k1","crit":null}"#,
        r#"{"alg":"RS256","kid":"k1","crit":[]}"#,
        r#"{"alg":"RS256","kid":"k1","crit":["exp"]}"#,
        r#"{"alg":"RS256","kid":"k1","b64":false}"#,
        r#"{"alg":"RS256","kid":"k1","b64":null}"#,
        r#"{"alg":"RS256","kid":"k1","b64":"false"}"#,
        r#"{"alg":"RS256","kid":"k1","b64":true,"b64":true}"#,
        r#"{"alg":"RS256","kid":"k1","typ":123}"#,
        r#"{"alg":"RS256","kid":"k1","typ":"JWT","typ":"JWT"}"#,
        r#"{"alg":"RS256","alg":"RS256","kid":"k1"}"#,
        r#"{"alg":"RS256","kid":"k1","kid":"k2"}"#,
        r#"{"kid":"k1"}"#,
        r#"["not","an","object"]"#,
        r#""string""#,
        r#"123"#,
    ] {
        assert!(
            parse_protected_header(&encode_header(rejected)).is_err(),
            "protected header must be rejected: {rejected}"
        );
    }

    let oversized = format!("{}.payload.sig", "A".repeat(MAX_PROTECTED_HEADER_BYTES + 1));
    assert!(parse_protected_header(&oversized).is_err());
    assert!(refuse_protected_header(&oversized));
    assert!(refuse_bearer_token(&oversized));
    assert!(refuse_bearer_token(&format!(
        "{}.payload.sig",
        "A".repeat(MAX_BEARER_TOKEN_BYTES)
    )));
}

#[test]
fn jwks_provider_wait_for_authority_change_wakes_immediately_on_key_rotation() {
    let fixture = JwksFixture::start(jwks("key-a"));
    let clock = Arc::new(TestClock::at(2_000));
    let provider = provider(&fixture, clock, LegacyScopeClaims::Reject);
    initialize(&provider).unwrap();

    ntex::rt::System::build()
        .name("jwks-authority-watch-test")
        .build(ntex::rt::DefaultRuntime)
        .block_on(async move {
            // Re-committing an identical key set must not spuriously wake waiters.
            let mut waiter = provider
                .wait_for_authority_change()
                .expect("JwksAuthenticationProvider supports push authority notifications");
            provider.refresh().await.unwrap();
            assert!(
                hive_router::tokio::time::timeout(Duration::from_millis(25), &mut waiter)
                    .await
                    .is_err(),
                "unchanged JWKS refresh must not fire an authority change notification"
            );

            // Rotating keys must wake the waiter immediately without waiting for polling.
            fixture.replace(jwks("key-b"));
            provider.refresh().await.unwrap();
            hive_router::tokio::time::timeout(SETTLE_TIMEOUT, waiter)
                .await
                .expect("key rotation must wake authority waiter immediately");
            assert_eq!(provider.verification_generation(), Some(2));
        });
}

#[cfg(feature = "auth-agql")]
#[test]
fn concurrent_role_scope_commits_preserve_generation_and_snapshot_agreement() {
    let keys = JwksFixture::start(jwks("key-a"));
    let catalogue = JwksFixture::start(signed_catalogue("key-a", 1_000, 1_100));
    let clock = Arc::new(TestClock::at(1_000));
    let provider = provider_with_catalogue(&keys, &catalogue, clock);
    initialize(&provider).unwrap();
    let catalogue_config = provider
        .config
        .role_scope_catalogue
        .clone()
        .expect("catalogue config");
    let raw_catalogue = RoleScopeCatalogue::new(
        "revision-7",
        [RoleScopeDefinition::new("inventory.read")],
        [RoleScopeGrant::new(
            "inventory-operator",
            "Inventory operator",
            ["inventory.read"],
        )],
    );
    let expires_at = UNIX_EPOCH + Duration::from_secs(1_100);

    let threads = 8;
    let commits_per_thread = 50;
    let barrier = std::sync::Barrier::new(threads);
    thread::scope(|scope| {
        for _ in 0..threads {
            let provider = provider.clone();
            let config = catalogue_config.clone();
            let raw_catalogue = raw_catalogue.clone();
            let barrier = &barrier;
            scope.spawn(move || {
                barrier.wait();
                for _ in 0..commits_per_thread {
                    let expansion = StaticRoleScopeExpansion::new(&raw_catalogue).unwrap();
                    let committed_gen = provider
                        .commit_role_scope_catalogue(&config, expires_at, expansion)
                        .unwrap();
                    let observed_gen = provider.authority_generation().unwrap();
                    assert!(
                        observed_gen >= committed_gen,
                        "authority_generation ({observed_gen}) must never lag behind a committed snapshot ({committed_gen})"
                    );
                }
            });
        }
    });

    // Initialization accepted the first snapshot.
    let expected_generation = 1 + (threads * commits_per_thread) as u64;
    let stored = provider
        .role_scope_cache
        .load_full()
        .expect("committed role-scope snapshot must be present");
    assert_eq!(stored.generation, expected_generation);
    assert_eq!(provider.authority_generation(), Some(expected_generation));

    let credential = token(
        "key-a",
        json!({
            "sub": "user-7",
            "iss": "https://issuer.test",
            "aud": "graphql-router",
            "exp": 9_000,
            "authorization_roles": ["inventory-operator"]
        }),
    );
    let principal = provider.authenticate_bearer(&credential).unwrap();
    assert_eq!(principal.authority_generation(), Some(expected_generation));
    assert_eq!(
        principal.authority_generation(),
        provider.authority_generation()
    );
}

fn rsa_jwk_with_alg(kid: &str, alg: Algorithm) -> JsonValue {
    let key = EncodingKey::from_rsa_pem(RSA_PRIVATE_KEY.as_bytes()).unwrap();
    let mut jwk = Jwk::from_encoding_key(&key, alg).unwrap();
    jwk.common.key_id = Some(kid.to_owned());
    jwk.common.public_key_use = Some(PublicKeyUse::Signature);
    serde_json::to_value(jwk).unwrap()
}

fn token_with_alg(kid: &str, alg: Algorithm, claims: JsonValue) -> String {
    let mut header = Header::new(alg);
    header.kid = Some(kid.to_owned());
    encode(
        &header,
        &claims,
        &EncodingKey::from_rsa_pem(RSA_PRIVATE_KEY.as_bytes()).unwrap(),
    )
    .unwrap()
}

#[test]
fn configured_allowed_algorithms_enforce_per_key_algorithm_binding() {
    // Empty allowed_algorithms fails configuration validation.
    let empty = JwksAuthenticationConfig::new(
        "https://issuer.test/jwks",
        "https://issuer.test",
        ["graphql-router"],
    )
    .unwrap()
    .with_allowed_algorithms([]);
    assert_eq!(
        JwksAuthenticationProvider::new(empty).unwrap_err().kind(),
        RouterErrorKind::InvalidConfiguration
    );

    let fixture = JwksFixture::start(
        json!({
            "keys": [
                rsa_jwk_with_alg("rsa-256", Algorithm::RS256),
                rsa_jwk_with_alg("rsa-384", Algorithm::RS384),
                rsa_jwk_with_alg("rsa-512", Algorithm::RS512),
                rfc9964_akp_jwk("mldsa-rot-1"),
            ]
        })
        .to_string(),
    );
    let clock = Arc::new(TestClock::at(1_000));
    let config =
        JwksAuthenticationConfig::new(fixture.url(), "https://issuer.test", ["graphql-router"])
            .unwrap()
            .with_allowed_algorithms([JwsAlgorithm::Rs256, JwsAlgorithm::Rs384])
            .with_cache_ttl(Duration::from_secs(60))
            .with_refresh_interval(Duration::from_secs(5))
            .with_clock(clock)
            .allow_insecure_loopback_http_for_development(true);
    assert_eq!(
        config.allowed_algorithms(),
        &[JwsAlgorithm::Rs256, JwsAlgorithm::Rs384]
    );
    let provider = JwksAuthenticationProvider::new(config).unwrap();
    initialize(&provider).unwrap();

    // Both configured algorithms verify under their own keys.
    assert_eq!(
        provider
            .authenticate_bearer(&token_with_alg("rsa-256", Algorithm::RS256, claims(1_100)))
            .unwrap()
            .subject(),
        "user-7"
    );
    assert_eq!(
        provider
            .authenticate_bearer(&token_with_alg("rsa-384", Algorithm::RS384, claims(1_100)))
            .unwrap()
            .subject(),
        "user-7"
    );

    // Algorithm confusion across allowed algorithms is refused: rsa-256 cannot
    // verify an RS384 token, and rsa-384 cannot verify an RS256 token.
    assert_eq!(
        provider
            .authenticate_bearer(&token_with_alg("rsa-256", Algorithm::RS384, claims(1_100)))
            .unwrap_err()
            .kind(),
        AuthenticationErrorKind::InvalidCredential
    );
    assert_eq!(
        provider
            .authenticate_bearer(&token_with_alg("rsa-384", Algorithm::RS256, claims(1_100)))
            .unwrap_err()
            .kind(),
        AuthenticationErrorKind::InvalidCredential
    );

    // An unconfigured algorithm (RS512) is refused even though the JWKS carried it.
    assert_eq!(
        provider
            .authenticate_bearer(&token_with_alg("rsa-512", Algorithm::RS512, claims(1_100)))
            .unwrap_err()
            .kind(),
        AuthenticationErrorKind::InvalidCredential
    );
}

#[cfg(feature = "auth-agql")]
#[test]
fn signed_role_scope_catalogue_verifies_under_configured_non_rs256_algorithm() {
    let keys = JwksFixture::start(
        json!({
            "keys": [
                rsa_jwk_with_alg("rsa-384", Algorithm::RS384),
                rfc9964_akp_jwk("mldsa-rot-1"),
            ]
        })
        .to_string(),
    );
    let raw_catalogue = RoleScopeCatalogue::new(
        "revision-agility",
        [RoleScopeDefinition::new("inventory.read")],
        [RoleScopeGrant::new(
            "inventory-operator",
            "Inventory operator",
            ["inventory.read"],
        )],
    );
    let cat_claims = RoleScopeCatalogueClaims::new(
        raw_catalogue.clone(),
        "https://issuer.test",
        "role-catalogue-clients",
        1_000,
        1_100,
    );
    let signature = token_with_alg(
        "rsa-384",
        Algorithm::RS384,
        serde_json::to_value(cat_claims).unwrap(),
    );
    let catalogue = JwksFixture::start(
        serde_json::to_string(&SignedRoleScopeCatalogue::new(raw_catalogue, signature)).unwrap(),
    );
    let role_scope = RoleScopeCatalogueConfig::new(catalogue.url(), "role-catalogue-clients")
        .unwrap()
        .with_cache_ttl(Duration::from_secs(10))
        .allow_insecure_loopback_http_for_development(true);
    let config =
        JwksAuthenticationConfig::new(keys.url(), "https://issuer.test", ["graphql-router"])
            .unwrap()
            .with_allowed_algorithms([JwsAlgorithm::Rs256, JwsAlgorithm::Rs384])
            .with_cache_ttl(Duration::from_secs(100))
            .with_refresh_interval(Duration::from_secs(5))
            .with_clock(Arc::new(TestClock::at(1_000)))
            .allow_insecure_loopback_http_for_development(true)
            .with_role_scope_catalogue(role_scope);
    let provider = JwksAuthenticationProvider::new(config).unwrap();
    initialize(&provider).unwrap();
    refresh_catalogue(&provider).unwrap();

    let bearer = token_with_alg(
        "rsa-384",
        Algorithm::RS384,
        json!({
            "sub": "user-7",
            "iss": "https://issuer.test",
            "aud": "graphql-router",
            "exp": 1_100,
            "authorization_roles": ["inventory-operator"],
        }),
    );
    assert_eq!(
        provider.authenticate_bearer(&bearer).unwrap().scopes(),
        &["inventory.read"]
    );
}

#[test]
fn pq_sized_16kb_authorization_header_and_mixed_rotation_jwks_pass_size_guards() {
    // Default HTTP request header limit and bearer token ceiling both comfortably
    // accommodate >= 16 KiB headers/tokens (ML-DSA-65 ~4.9 KB, ML-DSA-87 ~6.7 KB).
    let limits = crate::RequestLimits::default();
    assert!(limits.max_request_header_bytes >= 16 * 1024);
    const { assert!(MAX_BEARER_TOKEN_BYTES >= 16 * 1024) };

    // A mixed rotation JWKS with RSA keys and multiple ~3.5 KiB ML-DSA-87 AKP keys
    // fits comfortably within MAX_JWKS_KEYS (128) and DEFAULT_MAX_JWKS_BYTES (1 MiB).
    let mut mixed_keys = vec![rsa_jwk("rsa-old"), rsa_jwk("rsa-new")];
    for idx in 0..8 {
        mixed_keys.push(json!({
            "kty": "AKP",
            "alg": "ML-DSA-87",
            "use": "sig",
            "kid": format!("mldsa87-{idx}"),
            "pub": "A".repeat(3_456),
        }));
    }
    let mixed_document = json!({"keys": mixed_keys}).to_string();
    assert!(mixed_document.len() > 28 * 1024);
    assert!(mixed_document.len() < DEFAULT_MAX_JWKS_BYTES);

    let fixture = JwksFixture::start(mixed_document);
    let clock = Arc::new(TestClock::at(1_000));
    let provider = provider(&fixture, clock, LegacyScopeClaims::Reject);
    initialize(&provider).unwrap();

    // Build an exactly 16 KiB `Authorization: Bearer <token>` header value.
    let mut padded_claims = claims(1_100);
    padded_claims["pq_pad"] = json!("p".repeat(11_900));
    let mut bearer_token = token("rsa-new", padded_claims.clone());
    while "Bearer ".len() + bearer_token.len() < 16 * 1024 {
        let current = padded_claims["pq_pad"].as_str().unwrap().len();
        padded_claims["pq_pad"] = json!("p".repeat(current + 12));
        bearer_token = token("rsa-new", padded_claims.clone());
    }
    let authorization_header = format!("Bearer {bearer_token}");
    assert!(
        authorization_header.len() >= 16 * 1024
            && authorization_header.len() <= limits.max_request_header_bytes,
        "header length {}",
        authorization_header.len()
    );
    let extracted = crate::server::strict_bearer_token(&authorization_header)
        .expect("16 KiB Authorization: Bearer header must pass strict bearer parser");
    assert_eq!(
        provider.authenticate_bearer(extracted).unwrap().subject(),
        "user-7"
    );

    // Oversized bearer token exceeding MAX_BEARER_TOKEN_BYTES fails closed.
    let mut oversize_claims = claims(1_100);
    oversize_claims["pq_pad"] = json!("p".repeat(MAX_BEARER_TOKEN_BYTES));
    let oversize_token = token("rsa-new", oversize_claims);
    assert!(oversize_token.len() > MAX_BEARER_TOKEN_BYTES);
    assert_eq!(
        provider
            .authenticate_bearer(&oversize_token)
            .unwrap_err()
            .kind(),
        AuthenticationErrorKind::InvalidCredential
    );
}

#[cfg(not(feature = "pqc"))]
#[test]
fn ml_dsa_configuration_and_tokens_fail_closed_without_pqc_feature() {
    for alg in [
        JwsAlgorithm::MlDsa44,
        JwsAlgorithm::MlDsa65,
        JwsAlgorithm::MlDsa87,
    ] {
        let config = JwksAuthenticationConfig::new(
            "https://issuer.test/jwks",
            "https://issuer.test",
            ["graphql-router"],
        )
        .unwrap()
        .with_allowed_algorithms([JwsAlgorithm::Rs256, alg]);
        let error = JwksAuthenticationProvider::new(config).unwrap_err();
        assert_eq!(error.kind(), RouterErrorKind::InvalidConfiguration);
        assert!(
            error.to_string().contains("pqc"),
            "error for {alg} must state that `pqc` feature is required, got: {error}"
        );
    }

    // With `pqc` off, a mixed RS256 + AKP JWKS keeps RS256 working while
    // refusing any ML-DSA-65 bearer token and failing closed on AKP-only JWKS.
    let fixture = JwksFixture::start(
        json!({
            "keys": [
                rsa_jwk("rsa-key-1"),
                rfc9964_akp_jwk("mldsa-key-1"),
            ]
        })
        .to_string(),
    );
    let clock = Arc::new(TestClock::at(1_000));
    let provider = provider(&fixture, clock, LegacyScopeClaims::Reject);
    initialize(&provider).unwrap();

    assert_eq!(
        provider
            .authenticate_bearer(&token("rsa-key-1", claims(1_100)))
            .unwrap()
            .subject(),
        "user-7"
    );

    // An ML-DSA-65 compact JWS fails closed.
    let pq_header = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"alg":"ML-DSA-65","typ":"JWT","kid":"mldsa-key-1"}"#);
    let pq_payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(&claims(1_100)).unwrap());
    let pq_sig = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([0u8; 3309]);
    let pq_token = format!("{pq_header}.{pq_payload}.{pq_sig}");
    assert_eq!(
        provider.authenticate_bearer(&pq_token).unwrap_err().kind(),
        AuthenticationErrorKind::InvalidCredential
    );
}

#[cfg(feature = "pqc")]
mod pqc_tests {
    use super::*;
    use std::future::Future;
    use std::pin::Pin;

    use agql_auth::{
        AccessTokenOnlyRequest, AdditionalTokenRolesProvider, AuthConfig, AuthService, AuthUser,
        FixedClock, JwtSigningConfig, MlDsaParameterSet, RefreshTokenRevocationReason,
        RefreshTokenStore, SessionContext, SessionIssueRequest, StoredRefreshToken, StoredUser,
        UserStore,
    };

    /// Test-only synthetic ML-DSA-65 PKCS#8 seed PEM matching
    /// `OPENSSL_ML_DSA_65_SIGNED_CATALOGUE_JWS` below. Protects nothing.
    const TEST_ML_DSA_65_SEED_PEM: &str = "-----BEGIN PRIVATE KEY-----\n\
MDQCAQAwCwYJYIZIAWUDBAMSBCKAIEye0OArogCIInsaNxvnU4zpxC1VVUnysB6T\n\
gcbP8qiO\n\
-----END PRIVATE KEY-----\n";

    /// Compact JWS over `RoleScopeCatalogueClaims` (`revision-mldsa-65`,
    /// `inventory-operator` -> `inventory.read`, `inventory.write`, `iat=1700000000`,
    /// `exp=1700000300`, `iss="https://issuer.test"`, `aud="role-catalogue-clients"`,
    /// `kid="mldsa65-cat-1"`), signed with OpenSSL 3.5.5 pure ML-DSA-65.
    const OPENSSL_ML_DSA_65_SIGNED_CATALOGUE_JWS: &str = "eyJhbGciOiJNTC1EU0EtNjUiLCJ0eXAiOiJKV1QiLCJraWQiOiJtbGRzYTY1LWNhdC0xIn0.eyJjYXRhbG9ndWUiOnsidmVyc2lvbiI6InJldmlzaW9uLW1sZHNhLTY1Iiwic2NvcGVzIjpbeyJzY29wZSI6ImludmVudG9yeS5yZWFkIiwiZXhhY3RPbmx5IjpmYWxzZX0seyJzY29wZSI6ImludmVudG9yeS53cml0ZSIsImV4YWN0T25seSI6ZmFsc2V9XSwicm9sZXMiOlt7ImlkIjoiaW52ZW50b3J5LW9wZXJhdG9yIiwibmFtZSI6IkludmVudG9yeSBvcGVyYXRvciIsInNjb3BlcyI6WyJpbnZlbnRvcnkucmVhZCIsImludmVudG9yeS53cml0ZSJdfV0sImV4YWN0T25seVNjb3BlUGF0dGVybnMiOltdfSwicHVycG9zZSI6InJvbGVfc2NvcGVfY2F0YWxvZ3VlIiwiaXNzIjoiaHR0cHM6Ly9pc3N1ZXIudGVzdCIsImF1ZCI6InJvbGUtY2F0YWxvZ3VlLWNsaWVudHMiLCJpYXQiOjE3MDAwMDAwMDAsImV4cCI6MTcwMDAwMDMwMH0.krixdhOCZbWfNVIhFIZAmRAgThKlRkfllFwoRcMyPKeAA5QPgWD-xzzjGW09MeoDsDQCfGfbRWKpsps-s3oifdzzPdCNpWmgU9CZZXWa4noDFEdZmH83wezyMMQ3W4xxPQfMTOwRkGGBxoDpPwULrr1R8cTmbEJmlMh7h3sRMpJAH6j5cuqlA70itN_Z3Kf-5tXRjOC3TKiiCVnbW3IBtr-A5UYX_oz5QqWd_Vyq_8mClF2h4b1S_c_QFC30c5VIIvlJG3LtjjyF7tBbk1zZrp-2QTDjwIev59ceXpUSckGyS6JFGN1DbHXgizu-lZhvdNtD_jCERZSIY0dtfUTktPdcNLjP0YOJUMN8guDN2tw09_RP38Mz64LCN5QY_Oq2GRs6SjTPwu_6fkume7Uiis3RXbO505iJEADkogi9JRGtu-IjnUlSx3alR0AJPDmvAmTCHLOdWZd2eucxleRkly9i77aakdS8JXSs5E-qn1fetyR4fRbKF6Lxjh7uyDH4_jLpq8oRU9tKc2kNzXdRgoerSrCks8bTMmVfW270iXGFUkWEzjOk0_nqyHoL2c1y7pz68zDABeQg8YBEAaTHgMgsoA9hysFZBf_xU9RlrvLLzIdjhpUXmNzhwygoloP5epgWGdk4b33qRHJC_YsZr69hrsPO5bkS8f-kKvCLuFz1Esix8PsfZfAE06cyMdYKWgFy4gIgqL9UggL5LrSnp2NKTrepW1f_i3qC2SxrkAQ6lBUUV7kfUzEOV9EcwS7gavHK-mZeqflmdZVaktZGZJfGzs0ojlzOp0V6gqiXDloQG0KsWjkY_Fl3qC9bADI4m2aoRsOkuponygaFJJmJezGltCRajP5wF5WlTU6cOCLApYiV9XMx6O9MEojJQjXGVgMkV_POEXfm_9epVXty-SwQyQZAhZq5_xWV51d_Bj7voiPxHobZmUjpTSwg0Yap6foglCVn4LcpySQ8drw0IS1l8s3hrO5ZEJzACpaLDZxLmZdmslltEFzMEYX7ppSEk5PFgKy2lnih1AsEYRAOF-2IWNYYDgtN0TdsSGpCEyKVPUopgHZ6UsmtkSZinSFuOYxlUtUaur80zWjTGwt-UuZPUJ57-UklzfSrV3jLiFPzF8NPA_yxk6FkBYJnURVr-ZXSbxyHFm7bPWf6wZhJbqvA2wi1Nlw_IdhDEj_Ka8MTNlWX-1rAovfIWtZIBaV-vqLPumWyimumHfO0HDVfXrbc3sGUhQnkNxea8SshRz90ZIYeODna6ozqLnN77BqAnPNa0weul7eQItMvx5koOzeilUIWamifLCAmONhGLlDKYpPg712-WrVxYZVz8Mn9hbkLVlXqeSDZio5rEw2vOekpqLbhnez348BtvrIsW2v_9tu9jRKaBEzIPOx2jMrbOAQv4MFltMLAAZQW3KZ83YqWP_lTjbAjbLY_Bxabr0iFBVqS2V4WXeebUTL6YngKaMIfR1T-b2rai8_NF2Djg0Un8I-kgd66DXh0PsparGHJwy5oqxi5WDovrstYxmXGaRcwQq3LIZBi4uVVSAxiVTv4nQ0gXBUn5xKEo5L8WXNFhB04acyU2WA4FplxGTLpK0KFsZn3IH9eRFNlBBvFv5oGkn0EeuV9P0cRKJZCV3wddqr_80Tn01ldsOUuNc6_gaMOSbgt-KA4T9SUJhjsqXeZmn08vKjP-RN4V-d6KXviV2epyjibJGgavN4w6bUFz_mCFf63EWlvr3PlSTE_BGwmyVe9twTcP57OAASdKSK3NsihUSqE2-A35_Js_meBuR0qsCvcxIe8VGicJ2X10sNPHkyt2TmiJh3jymxTmMogTsnw1-9Q0zq_aceys3GSeZbqamcFA78isvxmEc8ErtnCafZj4nPAsTwKi_DgYlps6mlnrx5ZEVQwb95j0NVMOIwVI9yTIUkya0S4e7-n_kLnK_ekre9WNku_T_oHmRXz__k2zf_SkFo2DOoODl2MGhNTxKq-L6RKHYEaNVK1uWY_Xj7fNuLcX7cP_PKyoE6oMY_aOEeY_fPjdS1w6A1ZGrd_dFSIgxB-yW5hzFgxMrmfWJsQGatmMICQBi2jv8svovPsQknP_Fq_iImNjBlBdjKXFRkh2x7W7BNrpwfplOl9BcM0ovrS7vMYmdg7NzL_tb-ZOc2-POhNkemG6Sap33SSqqogEqlLrHUDqUhQt77mUlwEL9-K8ANzLiJ5Cj7Dig2Z24Qz-wG201X69pUYdFX45AbScM1HutHDr2GeGRJhdZDgwPUIGl3SwTePDMiekZDVeqq2O5vfgVjp85OLinbfIH_TR8Yv8WJAFwNFjWDbD5niIAcp-vnfNShuvrxI_vAMTCrnWdSUjz083npJUWkHCCUeEVSsLTONfvEBs2ixY4RTbaamd5CU3ksLBtq8KDIUw2Iai3RHsadUoxbQZq2QjNAxjmM4fkRahUGOqeWF-yMB_V134G3a9AYCbMLrqosUl9RkADozH_oJ9B1TisctcYzBHcEcJ9BbFN2tNLV6xQ8CHcA12x94pBKhDTYXehxodd3kAmXhBN8i073Rjgw16SH3vCe-UiZL_cZ1lYyrI25Q1bhWRz6nLUMfMUomQmQ1hmfyd0ZW9c-FPFfv6wMhy62H_xKLphxnAlRRqp_fcTIgo71o4igfqvcS0-v1R7-pQtMSXqu_Qaplt0icuXaJgD6BZ39f-lQpNvtXHPv06vdpY5Bu6fL28jUmPibdn4LQ0qEZR3nLuwQfkYMcaVMDN66I-b_t6nBiC7JYFMyI50wRqxs2gp4z5hjYRHiSGwq4bPNkus_kSsGQKrWR5B158XXoqURRrTylttN7D2XPE83weOlmvaQy4XZFlqy9Xl6q30XDNcG63auWrvSaTvrvw3jqi0WKAr_0IFqmgkqCOQ5tAdDVJS4ScL4LwG4oFcHll-rBiFcFs_VTBkZZCQgrkQYrsJ4zWIiuvxVQsr5D1L5Ox28u_Iag88eAxfs3z9Dnd3MjxvSvYYD-4FyqfBIcUUZeDST0tN1T780xj6M8EWe94KhKsYmnm5KasWvAsackwA5pxfVuMOOIeiLJGfvFbYGkcZWynzo3m2jdZy41LOi2HegjPefZAXgzS76EQ59qlminGiXBvmBVhjjmYIHUAQX7YQND7H_ZKvMlNGyhnzMG9hm-bgwtKnLsCBBpF_p5uKOamMJNz0cLxIemu50WfObQy8hQbE1eJIrWAnEMOmL_kgrbJndHP7T3jxUylKFVtCZx2mTUoFZmJy24mYkHuaBZQaJauxCo6poSzJBCOatPlgO8tH8v_GLShNJPqRj01jpxvhotnUdApOaHjj2Ug8oszKQdQC2eQsDerkVfEQE4dEtTue6O-c514KSDMIJOZ4krzfNnHh4kMVaXZ5EW9nLQckQFC2cjD73UeqnZmCW2JvBNlgvIJOBbLURm3SHztfLUf0Ef43y9gIr_38-T12pDe_QRtEcAaeeqRQk1ZWOu-Bb3jFq30O-1H_9ZfdIIAril_t7gq4vhe4yLOBDdWNFahEYRUBLcEAm2jBc2-87ZaW6eDDOHOxdBTnUw2YRtrDs2Ia78ibv8Xzn6l4jJ6ei8HRTsydKjdV_gTZwX_W0L7BudVx7XH9Hc2S__S0Izsnm-V5TAuGGVza35QxOHWn0jKkPmEsTsstplBRelr0-gJNacd-emBdCu-jw4T-pXx76NhQU33iFJfc1eybHPax-O51lv4JA2cORylqNHhVE23wrjR-HSZ-xHryqnskaMHAm7P7pHOwz_YMdHB1fupXnXjQKkhw4YW6w2fZ0FRS99k5VCwSZLWk-nOT0QQ9240CGfOJM75DCPzMRlu3-6umuwN8Uui40plAlYLXinZXDJ1DcoFpU5bG-gxLqpOaPmSsdupIXhkDQfE7A9L2nBW1Bme8yp-8ZnbY9OvFfQPIoaMIxdczsEwJIgu_TM0SXCNUIcDpWRCC0MSxPBnQTyZreObLPtCH-2w-N590vGyxjKgx0XY-psT08by7hQUmPkeI3gZqiokf05RYPkuom-LMaIc3cLHPJzeC130Cbd9-olRQABJcPHMMySZ9i2rNvyYPv2VOkqVLo-4rvk4l1Bnj8fzTkciFOVIWGz8rTdg8ecF1gP_VRED5Eb5iFtMOTkuQ5pdPEAt8ZXdpBd-KvS9aj0zWiC8tg_88J7HdLNUQ0DMCK5Bbijpg089Ecf81tgT9jmuwimDBQTyQy-o8cnEjWyEakN4wIJnO1r8Ty3ayIfZoosUXDZCxJeG9cD8o0PrKs8nlv__rxVfFE4RcoohIfJAmozohpE4N8YOhmu3I08cqfF8PaWVjN2LJ8rbqkVKS08Zc_eHihRYaXG5SE7WGikssQGCxtFdn2yCh0_Q4b-AAAAAAAAAAAAAAAAAAAAAAAAAwoRGB8l";

    #[derive(Default)]
    struct NoopStore;

    impl UserStore for NoopStore {
        fn find_user_by_principal<'life0, 'life1, 'async_trait>(
            &'life0 self,
            _principal: &'life1 str,
        ) -> Pin<Box<dyn Future<Output = AuthResult<Option<StoredUser>>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async { Ok(None) })
        }

        fn find_user_by_id<'life0, 'life1, 'async_trait>(
            &'life0 self,
            _user_id: &'life1 str,
        ) -> Pin<Box<dyn Future<Output = AuthResult<Option<StoredUser>>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async { Ok(None) })
        }
    }

    impl RefreshTokenStore for NoopStore {
        fn insert_refresh_token<'life0, 'async_trait>(
            &'life0 self,
            _token: StoredRefreshToken,
        ) -> Pin<Box<dyn Future<Output = AuthResult<()>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async { Ok(()) })
        }

        fn find_refresh_token_by_hash<'life0, 'life1, 'async_trait>(
            &'life0 self,
            _token_hash: &'life1 str,
        ) -> Pin<
            Box<dyn Future<Output = AuthResult<Option<StoredRefreshToken>>> + Send + 'async_trait>,
        >
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async { Ok(None) })
        }

        fn revoke_refresh_token<'life0, 'async_trait>(
            &'life0 self,
            _token_id: uuid::Uuid,
            _revoked_at: time::OffsetDateTime,
            _replaced_by_token_id: Option<uuid::Uuid>,
            _reason: RefreshTokenRevocationReason,
        ) -> Pin<Box<dyn Future<Output = AuthResult<()>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async { Ok(()) })
        }

        fn revoke_refresh_token_family<'life0, 'async_trait>(
            &'life0 self,
            _session_family_id: uuid::Uuid,
            _revoked_at: time::OffsetDateTime,
            _reason: RefreshTokenRevocationReason,
        ) -> Pin<Box<dyn Future<Output = AuthResult<()>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async { Ok(()) })
        }

        fn revoke_refresh_tokens_for_user<'life0, 'life1, 'async_trait>(
            &'life0 self,
            _user_id: &'life1 str,
            _revoked_at: time::OffsetDateTime,
            _reason: RefreshTokenRevocationReason,
        ) -> Pin<Box<dyn Future<Output = AuthResult<u64>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async { Ok(0) })
        }

        fn rotate_refresh_token<'life0, 'async_trait>(
            &'life0 self,
            _previous_token_id: uuid::Uuid,
            _replacement: StoredRefreshToken,
            _rotated_at: time::OffsetDateTime,
            _replaced_by_ip: Option<String>,
            _replaced_by_user_agent: Option<String>,
        ) -> Pin<Box<dyn Future<Output = AuthResult<bool>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async { Ok(false) })
        }
    }

    struct StaticRolesProvider(Vec<String>);

    impl AdditionalTokenRolesProvider for StaticRolesProvider {
        fn additional_token_roles<'life0, 'life1, 'async_trait>(
            &'life0 self,
            _user: &'life1 AuthUser,
        ) -> Pin<Box<dyn Future<Output = AuthResult<Vec<String>>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            let roles = self.0.clone();
            Box::pin(async move { Ok(roles) })
        }
    }

    fn ml_dsa_issuer(
        signing: JwtSigningConfig,
        now_unix: i64,
    ) -> AuthService<NoopStore, NoopStore> {
        let store = Arc::new(NoopStore);
        let config = AuthConfig::from_jwt_signing(signing)
            .with_issuer("https://issuer.test")
            .with_audience("graphql-router")
            .with_access_token_ttl(time::Duration::seconds(300));
        let now = time::OffsetDateTime::from_unix_timestamp(now_unix).unwrap();
        AuthService::new(config, store.clone(), store)
            .unwrap()
            .with_clock(Arc::new(FixedClock::new(now)))
    }

    fn issue_ml_dsa_token(
        issuer: &AuthService<NoopStore, NoopStore>,
        subject: &str,
        scopes: &[&str],
    ) -> String {
        let request = AccessTokenOnlyRequest::new(
            subject,
            vec![],
            scopes.iter().map(|scope| (*scope).to_owned()).collect(),
            SessionContext::default(),
        );
        issuer
            .issue_access_token_only(request)
            .unwrap()
            .access_token
    }

    fn issue_ml_dsa_session_token_with_roles(
        signing: JwtSigningConfig,
        now_unix: i64,
        subject: &str,
        authorization_roles: &[&str],
    ) -> String {
        let issuer = ml_dsa_issuer(signing, now_unix).with_additional_token_roles_provider(
            Arc::new(StaticRolesProvider(
                authorization_roles
                    .iter()
                    .map(|role| (*role).to_owned())
                    .collect(),
            )),
        );
        let subject = subject.to_owned();
        ntex::rt::System::build()
            .name("pqc-issue-session")
            .build(ntex::rt::DefaultRuntime)
            .block_on(async move {
                issuer
                    .issue_session(SessionIssueRequest::for_session_context(
                        subject,
                        SessionContext::default(),
                    ))
                    .await
                    .unwrap()
                    .access_token
                    .clone()
            })
    }

    fn first_jwk(issuer: &AuthService<NoopStore, NoopStore>) -> JsonValue {
        issuer.jwks().unwrap()["keys"][0].clone()
    }

    #[test]
    fn pqc_authenticates_ml_dsa_44_65_87_alongside_rs256_in_mixed_jwks_and_enforces_invariants() {
        let now_unix = 1_700_000_000_i64;
        let issuer_44 = ml_dsa_issuer(
            JwtSigningConfig::generate_ml_dsa(MlDsaParameterSet::MlDsa44, "mldsa-44-k1").unwrap(),
            now_unix,
        );
        let issuer_65 = ml_dsa_issuer(
            JwtSigningConfig::generate_ml_dsa(MlDsaParameterSet::MlDsa65, "mldsa-65-k1").unwrap(),
            now_unix,
        );
        let issuer_87 = ml_dsa_issuer(
            JwtSigningConfig::generate_ml_dsa(MlDsaParameterSet::MlDsa87, "mldsa-87-k1").unwrap(),
            now_unix,
        );
        let jwk_44 = first_jwk(&issuer_44);
        let jwk_65 = first_jwk(&issuer_65);
        let jwk_87 = first_jwk(&issuer_87);
        assert_eq!(jwk_44["kty"], "AKP");
        assert_eq!(jwk_65["alg"], "ML-DSA-65");
        assert_eq!(jwk_87["alg"], "ML-DSA-87");

        let mixed_jwks = json!({
            "keys": [
                rsa_jwk("rsa-k1"),
                jwk_44.clone(),
                jwk_65.clone(),
                jwk_87.clone(),
            ]
        });
        let fixture = JwksFixture::start(mixed_jwks.to_string());
        let clock = Arc::new(TestClock::at(now_unix as u64));
        let config =
            JwksAuthenticationConfig::new(fixture.url(), "https://issuer.test", ["graphql-router"])
                .unwrap()
                .with_allowed_algorithms([
                    JwsAlgorithm::Rs256,
                    JwsAlgorithm::MlDsa44,
                    JwsAlgorithm::MlDsa65,
                    JwsAlgorithm::MlDsa87,
                ])
                .with_cache_ttl(Duration::from_secs(60))
                .with_refresh_interval(Duration::from_secs(5))
                .with_clock(clock.clone())
                .allow_insecure_loopback_http_for_development(true);
        let provider = JwksAuthenticationProvider::new(config).unwrap();
        initialize(&provider).unwrap();

        let tok_rs256 = token("rsa-k1", claims(now_unix as u64 + 120));
        let tok_44 = issue_ml_dsa_token(&issuer_44, "user-44", &["orders.read"]);
        let tok_65 = issue_ml_dsa_token(&issuer_65, "user-65", &["orders.write"]);
        let tok_87 = issue_ml_dsa_token(&issuer_87, "user-87", &["orders.admin"]);

        // All four keys (RS256 + ML-DSA-44/65/87) authenticate from one mixed JWKS.
        assert_eq!(
            provider.authenticate_bearer(&tok_rs256).unwrap().subject(),
            "user-7"
        );
        let p44 = provider.authenticate_bearer(&tok_44).unwrap();
        assert_eq!(p44.subject(), "user-44");
        assert_eq!(p44.scopes(), &["orders.read"]);
        let p65 = provider.authenticate_bearer(&tok_65).unwrap();
        assert_eq!(p65.subject(), "user-65");
        assert_eq!(p65.scopes(), &["orders.write"]);
        let p87 = provider.authenticate_bearer(&tok_87).unwrap();
        assert_eq!(p87.subject(), "user-87");
        assert_eq!(p87.scopes(), &["orders.admin"]);

        // Tampered ML-DSA-65 signature fails closed.
        let mut tampered_bytes = tok_65.as_bytes().to_vec();
        let last = tampered_bytes.last_mut().unwrap();
        *last = if *last == b'A' { b'B' } else { b'A' };
        let tampered = String::from_utf8(tampered_bytes).unwrap();
        assert_eq!(
            provider.authenticate_bearer(&tampered).unwrap_err().kind(),
            AuthenticationErrorKind::InvalidCredential
        );

        // Mismatched header `alg` vs cached key `alg` fails closed (e.g. header
        // claims ML-DSA-44 for the ML-DSA-65 key, or ML-DSA-65 for the RS256 key).
        let parts: Vec<&str> = tok_65.split('.').collect();
        let mismatched_pq_header = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(r#"{"alg":"ML-DSA-44","typ":"JWT","kid":"mldsa-65-k1"}"#);
        let mismatched_pq = format!("{mismatched_pq_header}.{}.{}", parts[1], parts[2]);
        assert_eq!(
            provider
                .authenticate_bearer(&mismatched_pq)
                .unwrap_err()
                .kind(),
            AuthenticationErrorKind::InvalidCredential
        );
        let mismatched_rsa_header = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(r#"{"alg":"ML-DSA-65","typ":"JWT","kid":"rsa-k1"}"#);
        let mismatched_rsa = format!("{mismatched_rsa_header}.{}.{}", parts[1], parts[2]);
        assert_eq!(
            provider
                .authenticate_bearer(&mismatched_rsa)
                .unwrap_err()
                .kind(),
            AuthenticationErrorKind::InvalidCredential
        );

        // AKP key carrying `"priv"` fails closed and preserves last-known-good keys.
        let mut leaked_akp = jwk_65.clone();
        leaked_akp["priv"] = json!("A".repeat(43));
        fixture.replace(json!({"keys": [rsa_jwk("rsa-k1"), leaked_akp]}).to_string());
        assert_eq!(
            refresh(&provider).unwrap_err().kind(),
            AuthenticationErrorKind::Unavailable
        );
        assert_eq!(
            provider.authenticate_bearer(&tok_65).unwrap().subject(),
            "user-65"
        );

        // Truncated/wrong-length `pub` on an allowed ML-DSA-65 AKP key fails closed.
        let mut bad_pub_akp = jwk_65.clone();
        bad_pub_akp["pub"] = json!("AAAA");
        fixture.replace(json!({"keys": [rsa_jwk("rsa-k1"), bad_pub_akp]}).to_string());
        assert_eq!(
            refresh(&provider).unwrap_err().kind(),
            AuthenticationErrorKind::Unavailable
        );

        // Rotating to a new ML-DSA-65 key advances verification_generation and
        // rejects tokens from the retired key (AKP-only JWKS succeeds when allowed).
        let issuer_65_next = ml_dsa_issuer(
            JwtSigningConfig::generate_ml_dsa(MlDsaParameterSet::MlDsa65, "mldsa-65-k2").unwrap(),
            now_unix,
        );
        let tok_65_next = issue_ml_dsa_token(&issuer_65_next, "user-65-next", &["orders.read"]);
        fixture.replace(json!({"keys": [first_jwk(&issuer_65_next)]}).to_string());
        refresh(&provider).unwrap();
        assert_eq!(provider.verification_generation(), Some(2));
        assert_eq!(
            provider.authenticate_bearer(&tok_65).unwrap_err().kind(),
            AuthenticationErrorKind::InvalidCredential
        );
        assert_eq!(
            provider
                .authenticate_bearer(&tok_65_next)
                .unwrap()
                .subject(),
            "user-65-next"
        );

        // Disabling ML-DSA-65 in allowed_algorithms refuses ML-DSA-65 tokens
        // while keeping RS256 working against the same mixed JWKS.
        fixture.replace(json!({"keys": [rsa_jwk("rsa-k1"), jwk_65]}).to_string());
        let rs256_only_config =
            JwksAuthenticationConfig::new(fixture.url(), "https://issuer.test", ["graphql-router"])
                .unwrap()
                .with_allowed_algorithms([JwsAlgorithm::Rs256])
                .with_cache_ttl(Duration::from_secs(60))
                .with_refresh_interval(Duration::from_secs(5))
                .with_clock(clock)
                .allow_insecure_loopback_http_for_development(true);
        let rs256_only = JwksAuthenticationProvider::new(rs256_only_config).unwrap();
        initialize(&rs256_only).unwrap();
        assert_eq!(
            rs256_only
                .authenticate_bearer(&tok_rs256)
                .unwrap()
                .subject(),
            "user-7"
        );
        assert_eq!(
            rs256_only.authenticate_bearer(&tok_65).unwrap_err().kind(),
            AuthenticationErrorKind::InvalidCredential
        );
    }

    #[test]
    fn pqc_signed_role_scope_catalogue_verifies_under_both_rs256_and_ml_dsa_65() {
        let now_unix = 1_700_000_000_i64;
        let ml_dsa_signing =
            JwtSigningConfig::ml_dsa_from_pkcs8_pem(TEST_ML_DSA_65_SEED_PEM, "mldsa65-cat-1")
                .unwrap();
        let issuer = ml_dsa_issuer(ml_dsa_signing.clone(), now_unix);
        let ml_dsa_jwk = first_jwk(&issuer);

        let keys = JwksFixture::start(
            json!({
                "keys": [
                    rsa_jwk("rsa-cat-1"),
                    ml_dsa_jwk,
                ]
            })
            .to_string(),
        );

        let ml_dsa_catalogue_model = RoleScopeCatalogue::new(
            "revision-mldsa-65",
            [
                RoleScopeDefinition::new("inventory.read"),
                RoleScopeDefinition::new("inventory.write"),
            ],
            [RoleScopeGrant::new(
                "inventory-operator",
                "Inventory operator",
                ["inventory.read", "inventory.write"],
            )],
        );
        let ml_dsa_envelope_json = serde_json::to_string(&SignedRoleScopeCatalogue::new(
            ml_dsa_catalogue_model,
            OPENSSL_ML_DSA_65_SIGNED_CATALOGUE_JWS,
        ))
        .unwrap();

        let rs256_envelope_json =
            signed_catalogue_with_role("rsa-cat-1", now_unix, now_unix + 300, "inventory-operator");

        // Start with an RS256-signed role-scope catalogue.
        let catalogue = JwksFixture::start(rs256_envelope_json);
        let role_scope = RoleScopeCatalogueConfig::new(catalogue.url(), "role-catalogue-clients")
            .unwrap()
            .with_cache_ttl(Duration::from_secs(10))
            .allow_insecure_loopback_http_for_development(true);
        let clock = Arc::new(TestClock::at(now_unix as u64));
        let config =
            JwksAuthenticationConfig::new(keys.url(), "https://issuer.test", ["graphql-router"])
                .unwrap()
                .with_allowed_algorithms([JwsAlgorithm::Rs256, JwsAlgorithm::MlDsa65])
                .with_cache_ttl(Duration::from_secs(100))
                .with_refresh_interval(Duration::from_secs(5))
                .with_clock(clock.clone())
                .allow_insecure_loopback_http_for_development(true)
                .with_role_scope_catalogue(role_scope);
        let provider = JwksAuthenticationProvider::new(config).unwrap();
        initialize(&provider).unwrap();

        // Both RS256 and ML-DSA-65 bearer tokens expand roles against the RS256 catalogue.
        let rs256_bearer = token(
            "rsa-cat-1",
            json!({
                "sub": "user-rs256",
                "iss": "https://issuer.test",
                "aud": "graphql-router",
                "exp": now_unix + 120,
                "authorization_roles": ["inventory-operator"],
            }),
        );
        let ml_dsa_bearer = issue_ml_dsa_session_token_with_roles(
            ml_dsa_signing,
            now_unix,
            "user-mldsa",
            &["inventory-operator"],
        );
        assert_eq!(
            provider
                .authenticate_bearer(&rs256_bearer)
                .unwrap()
                .scopes(),
            &["inventory.read", "inventory.write"]
        );
        assert_eq!(
            provider
                .authenticate_bearer(&ml_dsa_bearer)
                .unwrap()
                .scopes(),
            &["inventory.read", "inventory.write"]
        );

        // Cross-algorithm rotation: switch the catalogue endpoint to the OpenSSL 3.5.5
        // ML-DSA-65 signed envelope and refresh!
        catalogue.replace(ml_dsa_envelope_json.clone());
        refresh_catalogue(&provider).unwrap();
        assert_eq!(provider.authority_generation(), Some(2));
        assert_eq!(
            provider
                .authenticate_bearer(&rs256_bearer)
                .unwrap()
                .scopes(),
            &["inventory.read", "inventory.write"]
        );
        assert_eq!(
            provider
                .authenticate_bearer(&ml_dsa_bearer)
                .unwrap()
                .scopes(),
            &["inventory.read", "inventory.write"]
        );

        // A provider that allows only RS256 refuses the ML-DSA-65 signed catalogue.
        let rs256_only_role_scope =
            RoleScopeCatalogueConfig::new(catalogue.url(), "role-catalogue-clients")
                .unwrap()
                .with_cache_ttl(Duration::from_secs(10))
                .allow_insecure_loopback_http_for_development(true);
        let rs256_only_provider = JwksAuthenticationProvider::new(
            JwksAuthenticationConfig::new(keys.url(), "https://issuer.test", ["graphql-router"])
                .unwrap()
                .with_allowed_algorithms([JwsAlgorithm::Rs256])
                .with_cache_ttl(Duration::from_secs(100))
                .with_refresh_interval(Duration::from_secs(5))
                .with_clock(clock)
                .allow_insecure_loopback_http_for_development(true)
                .with_role_scope_catalogue(rs256_only_role_scope),
        )
        .unwrap();
        initialize(&rs256_only_provider).unwrap();
        assert_eq!(
            refresh_catalogue(&rs256_only_provider).unwrap_err().kind(),
            AuthenticationErrorKind::Unavailable
        );
    }

    /// Deterministic test-only RFC 9964 ML-DSA-65 signer for constructing
    /// standard non-`agql-auth` OIDC/JWT bearer tokens with arbitrary headers
    /// and claims. Protects nothing.
    fn standard_ml_dsa_65_signer(seed_byte: u8) -> (ml_dsa::SigningKey<ml_dsa::MlDsa65>, String) {
        use ml_dsa::{Keypair as _, MlDsa65, Seed, SigningKey};

        let seed = Seed::from([seed_byte; 32]);
        let signing = SigningKey::<MlDsa65>::from_seed(&seed);
        let pub_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(signing.verifying_key().encode());
        (signing, pub_b64)
    }

    fn sign_standard_ml_dsa_65_with_header(
        signing: &ml_dsa::SigningKey<ml_dsa::MlDsa65>,
        header: JsonValue,
        payload: JsonValue,
    ) -> String {
        let header_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&header).unwrap());
        let payload_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&payload).unwrap());
        let signing_input = format!("{header_b64}.{payload_b64}");
        let signature = signing
            .expanded_key()
            .sign_deterministic(signing_input.as_bytes(), &[])
            .unwrap();
        let sig_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(signature.encode());
        format!("{signing_input}.{sig_b64}")
    }

    fn sign_standard_ml_dsa_65(
        signing: &ml_dsa::SigningKey<ml_dsa::MlDsa65>,
        kid: &str,
        payload: JsonValue,
    ) -> String {
        sign_standard_ml_dsa_65_with_header(
            signing,
            json!({ "alg": "ML-DSA-65", "typ": "JWT", "kid": kid }),
            payload,
        )
    }

    #[test]
    fn pqc_standard_non_agql_ml_dsa_jwt_matches_classical_claim_and_expiry_contract() {
        let now_unix = 1_700_000_000_u64;
        let (signing_65, pub_65_b64) = standard_ml_dsa_65_signer(0x42);
        let akp_jwk = json!({
            "kty": "AKP",
            "use": "sig",
            "alg": "ML-DSA-65",
            "kid": "oidc-mldsa-65",
            "pub": pub_65_b64,
        });
        let agql_issuer = ml_dsa_issuer(
            JwtSigningConfig::generate_ml_dsa(MlDsaParameterSet::MlDsa65, "agql-mldsa-65").unwrap(),
            now_unix as i64,
        );
        let agql_jwk = first_jwk(&agql_issuer);

        let fixture = JwksFixture::start(
            json!({
                "keys": [
                    rsa_jwk("rsa-k1"),
                    akp_jwk,
                    agql_jwk,
                ]
            })
            .to_string(),
        );
        let clock = Arc::new(TestClock::at(now_unix));
        let config =
            JwksAuthenticationConfig::new(fixture.url(), "https://issuer.test", ["graphql-router"])
                .unwrap()
                .with_allowed_algorithms([JwsAlgorithm::Rs256, JwsAlgorithm::MlDsa65])
                .with_leeway(Duration::from_secs(10))
                .with_cache_ttl(Duration::from_secs(60))
                .with_refresh_interval(Duration::from_secs(5))
                .with_clock(clock.clone())
                .allow_insecure_loopback_http_for_development(true);
        let provider = JwksAuthenticationProvider::new(config).unwrap();
        initialize(&provider).unwrap();

        // Standard non-agql-auth RFC 9964 ML-DSA-65 JWT carrying only standard
        // RFC 7519 claims (`iss`, `sub`, `aud`, `exp`, `scope`) — no `iat`,
        // `sid`, `roles`, `typ`, or `purpose`.
        let standard_token = sign_standard_ml_dsa_65(
            &signing_65,
            "oidc-mldsa-65",
            json!({
                "iss": "https://issuer.test",
                "sub": "oidc-user-1",
                "aud": "graphql-router",
                "exp": now_unix + 120,
                "scope": "orders.read orders.write",
            }),
        );
        let principal = provider.authenticate_bearer(&standard_token).unwrap();
        assert_eq!(principal.subject(), "oidc-user-1");
        assert_eq!(principal.scopes(), &["orders.read", "orders.write"]);
        assert_eq!(
            principal.expires_at(),
            Some(UNIX_EPOCH + Duration::from_secs(now_unix + 120))
        );

        // Multi-audience array `aud` matches classical behavior.
        let multi_aud_token = sign_standard_ml_dsa_65(
            &signing_65,
            "oidc-mldsa-65",
            json!({
                "iss": "https://issuer.test",
                "sub": "oidc-user-2",
                "aud": ["other-api", "graphql-router"],
                "exp": now_unix + 120,
            }),
        );
        let multi_aud = provider.authenticate_bearer(&multi_aud_token).unwrap();
        assert_eq!(multi_aud.subject(), "oidc-user-2");
        assert!(multi_aud.scopes().is_empty());

        // `agql-auth`-issued ML-DSA-65 tokens continue to authenticate cleanly
        // alongside standard non-`agql-auth` ML-DSA-65 and RS256 tokens.
        let agql_token = issue_ml_dsa_token(&agql_issuer, "agql-user-1", &["orders.admin"]);
        let agql_principal = provider.authenticate_bearer(&agql_token).unwrap();
        assert_eq!(agql_principal.subject(), "agql-user-1");
        assert_eq!(agql_principal.scopes(), &["orders.admin"]);

        let rs256_token = token("rsa-k1", claims(now_unix + 120));
        assert_eq!(
            provider
                .authenticate_bearer(&rs256_token)
                .unwrap()
                .subject(),
            "user-7"
        );

        // Expired ML-DSA-65 tokens report the same explicit `"expired"`
        // classification as expired RS256 tokens (respecting configured leeway).
        let rs256_expired = provider
            .authenticate_bearer(&token("rsa-k1", claims(now_unix - 10)))
            .unwrap_err();
        let ml_dsa_expired_standard = provider
            .authenticate_bearer(&sign_standard_ml_dsa_65(
                &signing_65,
                "oidc-mldsa-65",
                json!({
                    "iss": "https://issuer.test",
                    "sub": "oidc-user-1",
                    "aud": "graphql-router",
                    "exp": now_unix - 10,
                }),
            ))
            .unwrap_err();
        assert_eq!(
            ml_dsa_expired_standard.kind(),
            AuthenticationErrorKind::InvalidCredential
        );
        assert_eq!(
            ml_dsa_expired_standard.detail(),
            "bearer credential is expired"
        );
        assert_eq!(ml_dsa_expired_standard.detail(), rs256_expired.detail());

        // Within leeway (`exp + 10 > now`), token is still accepted.
        let within_leeway = sign_standard_ml_dsa_65(
            &signing_65,
            "oidc-mldsa-65",
            json!({
                "iss": "https://issuer.test",
                "sub": "oidc-user-1",
                "aud": "graphql-router",
                "exp": now_unix - 9,
                "nbf": now_unix + 10,
            }),
        );
        assert_eq!(
            provider
                .authenticate_bearer(&within_leeway)
                .unwrap()
                .subject(),
            "oidc-user-1"
        );

        // Expired `agql-auth`-issued ML-DSA-65 token also reports explicit `"expired"`.
        let expired_agql_issuer = ml_dsa_issuer(
            JwtSigningConfig::generate_ml_dsa(MlDsaParameterSet::MlDsa65, "agql-mldsa-65").unwrap(),
            (now_unix - 1_000) as i64,
        );
        let expired_agql_jwk = first_jwk(&expired_agql_issuer);
        let expired_agql_token =
            issue_ml_dsa_token(&expired_agql_issuer, "agql-expired", &["orders.read"]);
        fixture.replace(json!({ "keys": [rsa_jwk("rsa-k1"), expired_agql_jwk] }).to_string());
        refresh(&provider).unwrap();
        let ml_dsa_expired_agql = provider
            .authenticate_bearer(&expired_agql_token)
            .unwrap_err();
        assert_eq!(
            ml_dsa_expired_agql.kind(),
            AuthenticationErrorKind::InvalidCredential
        );
        assert_eq!(ml_dsa_expired_agql.detail(), "bearer credential is expired");

        // Re-install the standard AKP key for claim/header refusal checks.
        let akp_jwk_again = json!({
            "kty": "AKP",
            "use": "sig",
            "alg": "ML-DSA-65",
            "kid": "oidc-mldsa-65",
            "pub": pub_65_b64,
        });
        fixture.replace(json!({ "keys": [rsa_jwk("rsa-k1"), akp_jwk_again] }).to_string());
        refresh(&provider).unwrap();

        // Standard claim and header invariants fail closed identically to classical JWKS.
        for bad_token in [
            // Wrong issuer
            sign_standard_ml_dsa_65(
                &signing_65,
                "oidc-mldsa-65",
                json!({
                    "iss": "https://other.test",
                    "sub": "oidc-user-1",
                    "aud": "graphql-router",
                    "exp": now_unix + 120,
                }),
            ),
            // Array issuer (RFC 7519 requires single string)
            sign_standard_ml_dsa_65(
                &signing_65,
                "oidc-mldsa-65",
                json!({
                    "iss": ["https://issuer.test"],
                    "sub": "oidc-user-1",
                    "aud": "graphql-router",
                    "exp": now_unix + 120,
                }),
            ),
            // Wrong audience
            sign_standard_ml_dsa_65(
                &signing_65,
                "oidc-mldsa-65",
                json!({
                    "iss": "https://issuer.test",
                    "sub": "oidc-user-1",
                    "aud": "wrong-audience",
                    "exp": now_unix + 120,
                }),
            ),
            // Missing audience
            sign_standard_ml_dsa_65(
                &signing_65,
                "oidc-mldsa-65",
                json!({
                    "iss": "https://issuer.test",
                    "sub": "oidc-user-1",
                    "exp": now_unix + 120,
                }),
            ),
            // Immature `nbf` beyond leeway
            sign_standard_ml_dsa_65(
                &signing_65,
                "oidc-mldsa-65",
                json!({
                    "iss": "https://issuer.test",
                    "sub": "oidc-user-1",
                    "aud": "graphql-router",
                    "exp": now_unix + 120,
                    "nbf": now_unix + 11,
                }),
            ),
            // Legacy `scopes` rejected by default
            sign_standard_ml_dsa_65(
                &signing_65,
                "oidc-mldsa-65",
                json!({
                    "iss": "https://issuer.test",
                    "sub": "oidc-user-1",
                    "aud": "graphql-router",
                    "exp": now_unix + 120,
                    "scopes": ["orders.read"],
                }),
            ),
            // RFC 7515 `crit` header extension refused
            sign_standard_ml_dsa_65_with_header(
                &signing_65,
                json!({ "alg": "ML-DSA-65", "typ": "JWT", "kid": "oidc-mldsa-65", "crit": ["exp"] }),
                json!({
                    "iss": "https://issuer.test",
                    "sub": "oidc-user-1",
                    "aud": "graphql-router",
                    "exp": now_unix + 120,
                }),
            ),
            // RFC 7797 `b64: false` refused even without `crit`
            sign_standard_ml_dsa_65_with_header(
                &signing_65,
                json!({ "alg": "ML-DSA-65", "typ": "JWT", "kid": "oidc-mldsa-65", "b64": false }),
                json!({
                    "iss": "https://issuer.test",
                    "sub": "oidc-user-1",
                    "aud": "graphql-router",
                    "exp": now_unix + 120,
                }),
            ),
        ] {
            assert_eq!(
                provider.authenticate_bearer(&bad_token).unwrap_err().kind(),
                AuthenticationErrorKind::InvalidCredential
            );
        }

        // Legacy `scopes` array works when explicitly enabled.
        let legacy_provider = JwksAuthenticationProvider::new(
            JwksAuthenticationConfig::new(fixture.url(), "https://issuer.test", ["graphql-router"])
                .unwrap()
                .with_allowed_algorithms([JwsAlgorithm::MlDsa65])
                .with_legacy_scope_claims(LegacyScopeClaims::Accept)
                .with_cache_ttl(Duration::from_secs(60))
                .with_refresh_interval(Duration::from_secs(5))
                .with_clock(clock)
                .allow_insecure_loopback_http_for_development(true),
        )
        .unwrap();
        initialize(&legacy_provider).unwrap();
        let legacy_token = sign_standard_ml_dsa_65(
            &signing_65,
            "oidc-mldsa-65",
            json!({
                "iss": "https://issuer.test",
                "sub": "oidc-legacy-user",
                "aud": "graphql-router",
                "exp": now_unix + 120,
                "scopes": ["orders.read"],
            }),
        );
        assert_eq!(
            legacy_provider
                .authenticate_bearer(&legacy_token)
                .unwrap()
                .scopes(),
            &["orders.read"]
        );
    }

    #[test]
    fn pqc_allowlist_mismatch_and_duplicate_kid_collisions_fail_closed() {
        let now_unix = 1_700_000_000_u64;
        let (_, pub_65_a) = standard_ml_dsa_65_signer(0x11);
        let (_, pub_65_b) = standard_ml_dsa_65_signer(0x22);
        let akp_jwk_a = json!({
            "kty": "AKP",
            "use": "sig",
            "alg": "ML-DSA-65",
            "kid": "shared-kid",
            "pub": pub_65_a,
        });
        let akp_jwk_b = json!({
            "kty": "AKP",
            "use": "sig",
            "alg": "ML-DSA-65",
            "kid": "shared-kid",
            "pub": pub_65_b,
        });

        let clock = Arc::new(TestClock::at(now_unix));

        // 1. RS256-only JWKS with ML-DSA-65-only allowlist fails closed.
        let rsa_only_fixture =
            JwksFixture::start(json!({ "keys": [rsa_jwk("rsa-k1")] }).to_string());
        let mldsa_only_provider = JwksAuthenticationProvider::new(
            JwksAuthenticationConfig::new(
                rsa_only_fixture.url(),
                "https://issuer.test",
                ["graphql-router"],
            )
            .unwrap()
            .with_allowed_algorithms([JwsAlgorithm::MlDsa65])
            .with_cache_ttl(Duration::from_secs(60))
            .with_refresh_interval(Duration::from_secs(5))
            .with_clock(clock.clone())
            .allow_insecure_loopback_http_for_development(true),
        )
        .unwrap();
        assert_eq!(
            initialize(&mldsa_only_provider).unwrap_err().kind(),
            AuthenticationErrorKind::Unavailable
        );

        // 2. AKP-only JWKS with RS256-only allowlist fails closed.
        let akp_only_fixture =
            JwksFixture::start(json!({ "keys": [akp_jwk_a.clone()] }).to_string());
        let rs256_only_provider = JwksAuthenticationProvider::new(
            JwksAuthenticationConfig::new(
                akp_only_fixture.url(),
                "https://issuer.test",
                ["graphql-router"],
            )
            .unwrap()
            .with_allowed_algorithms([JwsAlgorithm::Rs256])
            .with_cache_ttl(Duration::from_secs(60))
            .with_refresh_interval(Duration::from_secs(5))
            .with_clock(clock.clone())
            .allow_insecure_loopback_http_for_development(true),
        )
        .unwrap();
        assert_eq!(
            initialize(&rs256_only_provider).unwrap_err().kind(),
            AuthenticationErrorKind::Unavailable
        );

        // 3. Duplicate `kid` collision between an RSA signing key and an AKP
        // signing key while both algorithms are allowed fails closed.
        let rsa_akp_collision_fixture = JwksFixture::start(
            json!({ "keys": [rsa_jwk("shared-kid"), akp_jwk_a.clone()] }).to_string(),
        );
        let mixed_provider = JwksAuthenticationProvider::new(
            JwksAuthenticationConfig::new(
                rsa_akp_collision_fixture.url(),
                "https://issuer.test",
                ["graphql-router"],
            )
            .unwrap()
            .with_allowed_algorithms([JwsAlgorithm::Rs256, JwsAlgorithm::MlDsa65])
            .with_cache_ttl(Duration::from_secs(60))
            .with_refresh_interval(Duration::from_secs(5))
            .with_clock(clock.clone())
            .allow_insecure_loopback_http_for_development(true),
        )
        .unwrap();
        assert_eq!(
            initialize(&mixed_provider).unwrap_err().kind(),
            AuthenticationErrorKind::Unavailable
        );

        // 4. Duplicate `kid` collision between two AKP signing keys while
        // ML-DSA is allowed fails closed.
        let akp_akp_collision_fixture =
            JwksFixture::start(json!({ "keys": [akp_jwk_a, akp_jwk_b] }).to_string());
        let akp_provider = JwksAuthenticationProvider::new(
            JwksAuthenticationConfig::new(
                akp_akp_collision_fixture.url(),
                "https://issuer.test",
                ["graphql-router"],
            )
            .unwrap()
            .with_allowed_algorithms([JwsAlgorithm::MlDsa65])
            .with_cache_ttl(Duration::from_secs(60))
            .with_refresh_interval(Duration::from_secs(5))
            .with_clock(clock)
            .allow_insecure_loopback_http_for_development(true),
        )
        .unwrap();
        assert_eq!(
            initialize(&akp_provider).unwrap_err().kind(),
            AuthenticationErrorKind::Unavailable
        );
    }
}

#[cfg(feature = "auth-agql")]
fn role_credential() -> String {
    token(
        "key-a",
        json!({
            "sub": "user-7", "iss": "https://issuer.test", "aud": "graphql-router",
            "exp": 1_100, "authorization_roles": ["inventory-operator"]
        }),
    )
}

/// A provider whose first catalogue load is retried almost at once.
#[cfg(feature = "auth-agql")]
fn provider_with_fast_retry(
    keys: &JwksFixture,
    catalogue: &JwksFixture,
    clock: Arc<TestClock>,
    request_timeout: Duration,
) -> JwksAuthenticationProvider {
    let retry = Duration::from_millis(20);
    let provider = provider_with_catalogue_config(keys, catalogue, clock, |config| {
        config.with_retry_backoff(retry, retry)
    })
    .unwrap();
    JwksAuthenticationProvider::new(provider.config.with_request_timeout(request_timeout)).unwrap()
}

/// Waits until the fixture has received this many requests and chosen the
/// response to the one it holds. Later changes then apply to later requests.
#[cfg(feature = "auth-agql")]
async fn settle_until_held(fixture: &JwksFixture, requests: usize) {
    settle_until("a request to be held", || {
        fixture.requests.load(Ordering::Relaxed) >= requests
            && fixture.hold_next.lock().unwrap().is_none()
    })
    .await;
}

/// Runs one test body on a runtime that keeps the background retry alive.
#[cfg(feature = "auth-agql")]
fn on_runtime(work: impl Future<Output = ()> + 'static) {
    ntex::rt::System::build()
        .name("role-scope-start-test")
        .build(ntex::rt::DefaultRuntime)
        .block_on(work);
}

#[cfg(feature = "auth-agql")]
async fn settle_until_catalogue_loads(provider: &JwksAuthenticationProvider) {
    settle_until("the role-scope catalogue to load", || {
        provider.role_scope_cache.load().is_some()
    })
    .await;
}

#[cfg(feature = "auth-agql")]
#[test]
fn first_role_bearer_after_initialization_is_accepted() {
    let keys = JwksFixture::start(jwks("key-a"));
    let catalogue = JwksFixture::start(signed_catalogue("key-a", 1_000, 1_010));
    let provider = provider_with_catalogue(&keys, &catalogue, Arc::new(TestClock::at(1_000)));
    initialize(&provider).unwrap();
    assert_eq!(
        provider
            .authenticate_bearer(&role_credential())
            .unwrap()
            .scopes(),
        &["inventory.read", "inventory.write"]
    );
    assert_eq!(keys.requests.load(Ordering::Relaxed), 1);
    assert_eq!(catalogue.requests.load(Ordering::Relaxed), 1);
    assert_eq!(provider.role_scope_refresh_failure_total(), 0);
}

/// Every unusable answer leaves role bearers refused and direct scopes usable,
/// and the retry needs no request to recover.
#[cfg(feature = "auth-agql")]
#[test]
fn failed_first_catalogue_load_recovers_without_a_request() {
    let valid = signed_catalogue("key-a", 1_000, 1_010);
    for (status, body) in [
        (503, valid.clone()),
        (200, valid[..valid.len() / 2].to_owned()),
        (200, signed_catalogue("other-key", 1_000, 1_010)),
        (200, signed_catalogue("key-a", 500, 600)),
    ] {
        let keys = JwksFixture::start(jwks("key-a"));
        let catalogue = JwksFixture::start(body);
        catalogue.set_status(status);
        let provider = provider_with_fast_retry(
            &keys,
            &catalogue,
            Arc::new(TestClock::at(1_000)),
            SETTLE_TIMEOUT,
        );
        let valid = valid.clone();
        on_runtime(async move {
            provider.initialize().await.unwrap();
            settle_until("the failed load to be retried", || {
                provider.role_scope_refresh_failure_total() >= 3
            })
            .await;
            assert!(provider.role_scope_cache.load().is_none());
            assert_eq!(
                provider
                    .authenticate_bearer(&role_credential())
                    .unwrap_err()
                    .kind(),
                AuthenticationErrorKind::Unavailable
            );
            assert!(
                provider
                    .authenticate_bearer(&token("key-a", claims(1_100)))
                    .is_ok()
            );

            catalogue.replace(valid);
            catalogue.set_status(200);
            settle_until_catalogue_loads(&provider).await;
            assert_eq!(
                provider
                    .authenticate_bearer(&role_credential())
                    .unwrap()
                    .scopes(),
                &["inventory.read", "inventory.write"]
            );
        });
    }
}

#[cfg(feature = "auth-agql")]
#[test]
fn slow_catalogue_delays_initialization_for_one_request_timeout_at_most() {
    let keys = JwksFixture::start(jwks("key-a"));
    let catalogue = JwksFixture::start(signed_catalogue("key-a", 1_000, 1_010));
    let provider = provider_with_fast_retry(
        &keys,
        &catalogue,
        Arc::new(TestClock::at(1_000)),
        Duration::from_millis(500),
    );
    // Held until the fixture drops, so only the timeout can end this attempt.
    catalogue.hold_next_response();
    on_runtime(async move {
        // Every retry fails until the assertions below have run.
        let fail_retries = async {
            settle_until_held(&catalogue, 1).await;
            catalogue.set_status(503);
        };
        let (initialized, ()) = futures::join!(provider.initialize(), fail_retries);
        initialized.unwrap();
        assert!(provider.role_scope_refresh_failure_total() >= 1);
        assert!(provider.authenticate_bearer(&role_credential()).is_err());
        assert!(
            provider
                .authenticate_bearer(&token("key-a", claims(1_100)))
                .is_ok()
        );
        catalogue.set_status(200);
        settle_until_catalogue_loads(&provider).await;
        assert!(provider.authenticate_bearer(&role_credential()).is_ok());
    });
}

#[cfg(feature = "auth-agql")]
#[test]
fn role_bearers_during_a_first_load_share_its_fetch() {
    let keys = JwksFixture::start(jwks("key-a"));
    let catalogue = JwksFixture::start(signed_catalogue("key-a", 1_000, 1_010));
    let clock = Arc::new(TestClock::at(1_000));
    let provider = provider_with_fast_retry(&keys, &catalogue, clock.clone(), SETTLE_TIMEOUT * 6);
    catalogue.set_status(503);
    catalogue.hold_next_response();
    on_runtime(async move {
        // The startup attempt fails only once the next response is also held,
        // so no retry can finish before the assertions below have run.
        let hold_the_retry = async {
            settle_until_held(&catalogue, 1).await;
            catalogue.set_status(200);
            // Replacing the hold releases the startup attempt.
            catalogue.hold_next_response();
        };
        let (initialized, ()) = futures::join!(provider.initialize(), hold_the_retry);
        initialized.unwrap();
        settle_until_held(&catalogue, 2).await;
        // Past the backoff, only the fetch in flight stops another one.
        clock.set(1_001);
        let credential = role_credential();
        for _ in 0..200 {
            assert_eq!(
                provider
                    .authenticate_bearer(&credential)
                    .unwrap_err()
                    .kind(),
                AuthenticationErrorKind::Unavailable
            );
            hive_router::tokio::task::yield_now().await;
        }
        catalogue.release_held_response();
        settle_until_catalogue_loads(&provider).await;
        assert!(provider.authenticate_bearer(&credential).is_ok());
        assert_eq!(catalogue.requests.load(Ordering::Relaxed), 2);
    });
}

/// A scheduled refresh does not coordinate with a requested one, so the fetches
/// themselves run one at a time.
#[cfg(feature = "auth-agql")]
#[test]
fn a_slow_older_catalogue_fetch_never_replaces_a_newer_snapshot() {
    let keys = JwksFixture::start(jwks("key-a"));
    let catalogue = JwksFixture::start(signed_catalogue("key-a", 1_000, 1_010));
    let provider = provider_with_fast_retry(
        &keys,
        &catalogue,
        Arc::new(TestClock::at(1_000)),
        SETTLE_TIMEOUT * 6,
    );
    on_runtime(async move {
        provider.initialize().await.unwrap();
        catalogue.replace(signed_catalogue_with_role("key-a", 1_000, 1_010, "old"));
        catalogue.hold_next_response();
        let newer = async {
            settle_until_held(&catalogue, 2).await;
            assert!(provider.role_scope_round.try_lock().is_none());
            catalogue.replace(signed_catalogue("key-a", 1_000, 1_010));
            let release = async { catalogue.release_held_response() };
            let (refreshed, ()) = futures::join!(provider.refresh_role_scope_catalogue(), release);
            refreshed.unwrap();
        };
        let (older, ()) = futures::join!(provider.refresh_role_scope_catalogue(), newer);
        older.unwrap();
        assert!(provider.authenticate_bearer(&role_credential()).is_ok());
    });
}

/// The issuer rotates its key between the JWKS fetch and the catalogue fetch.
#[cfg(feature = "auth-agql")]
#[test]
fn first_catalogue_load_recovers_from_a_key_rotation() {
    let keys = JwksFixture::start(jwks("key-a"));
    let catalogue = JwksFixture::start(signed_catalogue("key-b", 1_000, 1_010));
    catalogue.hold_next_response();
    let provider = provider_with_fast_retry(
        &keys,
        &catalogue,
        Arc::new(TestClock::at(1_000)),
        SETTLE_TIMEOUT,
    );
    on_runtime(async move {
        let rotate = async {
            settle_until("the first catalogue fetch", || {
                catalogue.requests.load(Ordering::Relaxed) == 1
            })
            .await;
            keys.replace(jwks("key-b"));
            catalogue.release_held_response();
        };
        let (initialized, ()) = futures::join!(provider.initialize(), rotate);
        initialized.unwrap();
        settle_until_catalogue_loads(&provider).await;
        assert_eq!(keys.requests.load(Ordering::Relaxed), 2);
    });
}

#[cfg(feature = "auth-agql")]
#[test]
fn catalogue_retry_ends_with_its_provider() {
    let keys = JwksFixture::start(jwks("key-a"));
    let catalogue = JwksFixture::start(signed_catalogue("key-a", 1_000, 1_010));
    catalogue.set_status(503);
    let provider = provider_with_fast_retry(
        &keys,
        &catalogue,
        Arc::new(TestClock::at(1_000)),
        SETTLE_TIMEOUT,
    );
    on_runtime(async move {
        provider.initialize().await.unwrap();
        settle_until("the failed load to be retried", || {
            provider.role_scope_refresh_failure_total() >= 2
        })
        .await;
        let cache = Arc::downgrade(&provider.role_scope_cache);
        drop(provider);
        settle_until("the retry task to end", || cache.strong_count() == 0).await;
    });
}
