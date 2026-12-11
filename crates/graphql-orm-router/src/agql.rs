use std::{
    fmt,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use agql_auth::{AccessTokenValidator, AuthError, HierarchicalScopeMatch, ScopeMatch};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;

use crate::{
    AuthenticatedPrincipal, AuthenticationError, AuthenticationProvider, RouterError,
    RouterErrorKind, ScopeMatcher, auth::is_plain_scope_character,
};

/// One-way resource-server adapter over the pinned `agql-auth` validator.
///
/// The pinned validator does not expose its configured audiences, so
/// [`AgqlAuthenticationProvider::new`] leaves
/// [`AuthenticationProvider::accepted_audiences`] as `None` unless the host
/// declares them with [`with_accepted_audiences`](Self::with_accepted_audiences).
/// Declaring audiences both enables the router's disjoint-audience check
/// between public and administrative providers and enforces that every
/// verified token's `aud` claim matches one of the declared audiences. A
/// router with an administrative listener refuses to start when either
/// provider reports no audiences, unless the host opts out with
/// [`AdminConfig::allow_unverified_audience_separation`](crate::AdminConfig::allow_unverified_audience_separation).
pub struct AgqlAuthenticationProvider {
    validator: Arc<AccessTokenValidator>,
    accepted_audiences: Option<Vec<String>>,
}

impl AgqlAuthenticationProvider {
    /// Wraps a host-configured public-key/JWKS access-token validator.
    ///
    /// Standard/legacy scope policy is configured directly on the validator.
    pub fn new(validator: Arc<AccessTokenValidator>) -> Self {
        Self {
            validator,
            accepted_audiences: None,
        }
    }

    /// Declares and enforces the exact token audiences accepted by this
    /// provider.
    ///
    /// Declaring audiences allows the router to verify that public and
    /// administrative providers do not share an audience, and additionally
    /// checks every validated token's `aud` claim against this set.
    ///
    /// # Errors
    ///
    /// Returns [`RouterErrorKind::InvalidConfiguration`] when `audiences` is
    /// empty or contains an empty or whitespace-only entry.
    pub fn with_accepted_audiences(
        mut self,
        audiences: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<Self, RouterError> {
        let mut normalized = Vec::new();
        for audience in audiences {
            let audience = audience.into();
            if audience.trim().is_empty() {
                return Err(RouterError::new(
                    RouterErrorKind::InvalidConfiguration,
                    "accepted audience must not be empty",
                ));
            }
            if !normalized.contains(&audience) {
                normalized.push(audience);
            }
        }
        if normalized.is_empty() {
            return Err(RouterError::new(
                RouterErrorKind::InvalidConfiguration,
                "at least one accepted audience is required",
            ));
        }
        self.accepted_audiences = Some(normalized);
        Ok(self)
    }

    /// Adapts the validator's exact or host-configured matcher to router policy.
    pub fn scope_matcher(&self) -> AgqlScopeMatcher {
        AgqlScopeMatcher::new(self.validator.scope_matcher())
    }
}

impl fmt::Debug for AgqlAuthenticationProvider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AgqlAuthenticationProvider")
            .field("accepted_audiences", &self.accepted_audiences)
            .finish_non_exhaustive()
    }
}

impl AuthenticationProvider for AgqlAuthenticationProvider {
    fn authenticate_bearer(
        &self,
        token: &str,
    ) -> Result<AuthenticatedPrincipal, AuthenticationError> {
        // The pinned validator does not check `crit` (RFC 7515 4.1.11) or
        // bound total token/header size, so the adapter refuses an oversized
        // bearer token, oversized header, or any critical extension before
        // calling it.
        if crate::jwt::refuse_bearer_token(token) {
            return Err(AuthenticationError::invalid_credential(
                "invalid bearer credential",
            ));
        }
        let user = self
            .validator
            .authenticate_access_token(token)
            .map_err(map_agql_error)?;
        if let Some(expected) = &self.accepted_audiences
            && !verified_token_matches_audience(token, expected)
        {
            return Err(AuthenticationError::invalid_credential(
                "invalid bearer credential",
            ));
        }
        let expires_at = user.token_claims.expires_at.ok_or_else(|| {
            AuthenticationError::invalid_credential("validated token has no usable expiry")
        })?;
        let expires_at = checked_system_time(expires_at.unix_timestamp_nanos()).map_err(|_| {
            AuthenticationError::invalid_credential("validated token has no usable expiry")
        })?;
        AuthenticatedPrincipal::new(user.user_id, user.scopes, Some(expires_at))
    }

    fn current_time(&self) -> Result<SystemTime, AuthenticationError> {
        // One sample supplies both seconds and fractional precision.
        checked_system_time(self.validator.current_time().unix_timestamp_nanos())
    }

    fn accepted_audiences(&self) -> Option<&[String]> {
        self.accepted_audiences.as_deref()
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum JwtAudienceClaim {
    One(String),
    Many(Vec<String>),
}

#[derive(Deserialize)]
struct JwtAudiencePayload {
    aud: JwtAudienceClaim,
}

/// Checks the `aud` claim of a compact JWS whose signature and claims were
/// already verified by the underlying `agql-auth` validator.
fn verified_token_matches_audience(token: &str, expected: &[String]) -> bool {
    let mut segments = token.split('.');
    let Some(_) = segments.next() else {
        return false;
    };
    let Some(payload) = segments.next() else {
        return false;
    };
    if segments.next().is_none() || segments.next().is_some() {
        return false;
    }
    let Ok(bytes) = URL_SAFE_NO_PAD.decode(payload) else {
        return false;
    };
    let Ok(claims) = serde_json::from_slice::<JwtAudiencePayload>(&bytes) else {
        return false;
    };
    match claims.aud {
        JwtAudienceClaim::One(audience) => expected.iter().any(|allowed| allowed == &audience),
        JwtAudienceClaim::Many(audiences) => audiences
            .iter()
            .any(|audience| expected.iter().any(|allowed| allowed == audience)),
    }
}

fn checked_system_time(unix_nanos: i128) -> Result<SystemTime, AuthenticationError> {
    let unavailable =
        || AuthenticationError::unavailable("authentication time is not representable");
    let magnitude = unix_nanos.checked_abs().ok_or_else(unavailable)?;
    let seconds = u64::try_from(magnitude / 1_000_000_000).map_err(|_| unavailable())?;
    let nanos = u32::try_from(magnitude % 1_000_000_000).map_err(|_| unavailable())?;
    let duration = Duration::new(seconds, nanos);
    if unix_nanos < 0 {
        UNIX_EPOCH.checked_sub(duration)
    } else {
        UNIX_EPOCH.checked_add(duration)
    }
    .ok_or_else(unavailable)
}

/// Router matcher backed by the exact pinned `agql-auth` matcher contract.
#[derive(Clone)]
pub struct AgqlScopeMatcher {
    matcher: Arc<dyn ScopeMatch>,
}

impl AgqlScopeMatcher {
    /// Adapts a host-configured `agql-auth` matcher to router policy without
    /// checking its syntax.
    ///
    /// # Warning
    ///
    /// The router cannot inspect an opaque matcher. Scope-template values may
    /// contain ASCII letters, digits, `-` and `_`, so a matcher whose
    /// separator or wildcard is made of those characters would split or widen
    /// a rendered scope. For example, separator `-` turns the value `a-b` into
    /// two segments. Use [`hierarchical`](Self::hierarchical) for an `agql-auth`
    /// hierarchical matcher, which refuses that syntax. Pass only matchers
    /// whose syntax preserves scope-template boundaries and exact-only
    /// requirements to this constructor.
    pub fn new(matcher: Arc<dyn ScopeMatch>) -> Self {
        Self { matcher }
    }

    /// Adapts an `agql-auth` hierarchical matcher after checking its
    /// scope-template syntax and exact-only patterns.
    ///
    /// # Errors
    ///
    /// Returns [`RouterErrorKind::InvalidConfiguration`] when the separator is
    /// an ASCII letter, digit, `-` or `_`, the wildcard consists only of
    /// those characters or contains the separator, or an exact-only pattern
    /// embeds the wildcard within a segment.
    pub fn hierarchical(matcher: HierarchicalScopeMatch) -> Result<Self, RouterError> {
        let separator = matcher.options().separator;
        let wildcard = matcher.options().wildcard.as_str();
        validate_hierarchical_syntax(separator, wildcard)?;
        // Embedded wildcards match literally and can remove an exact-only
        // requirement, so check the configured patterns directly.
        for pattern in &matcher.options().exact_only_scope_patterns {
            if pattern
                .split(separator)
                .any(|segment| segment != wildcard && segment.contains(wildcard))
            {
                return Err(RouterError::new(
                    RouterErrorKind::InvalidConfiguration,
                    format!(
                        "scopeMatcher exactOnlyScopePatterns entry {pattern:?} embeds wildcard {wildcard:?} \
                         in a segment. Rewrite it with the wildcard as a whole segment, such as \
                         `records{separator}{wildcard}`."
                    ),
                ));
            }
        }
        Ok(Self::new(Arc::new(matcher)))
    }
}

/// Requires unambiguous segment syntax outside scope-template values.
pub(crate) fn validate_hierarchical_syntax(
    separator: char,
    wildcard: &str,
) -> Result<(), RouterError> {
    if is_plain_scope_character(separator) {
        return Err(RouterError::new(
            RouterErrorKind::InvalidConfiguration,
            "scope matcher separator must not be a letter, digit, `-` or `_`",
        ));
    }
    if wildcard.chars().all(is_plain_scope_character) {
        return Err(RouterError::new(
            RouterErrorKind::InvalidConfiguration,
            "scope matcher wildcard must contain a character other than a letter, digit, `-` or `_`",
        ));
    }
    if wildcard.contains(separator) {
        return Err(RouterError::new(
            RouterErrorKind::InvalidConfiguration,
            "scope matcher wildcard must not contain the separator",
        ));
    }
    Ok(())
}

impl fmt::Debug for AgqlScopeMatcher {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("AgqlScopeMatcher(..)")
    }
}

impl ScopeMatcher for AgqlScopeMatcher {
    fn matches(&self, granted: &str, required: &str) -> bool {
        self.matcher.matches(granted, required)
    }
}

fn map_agql_error(error: AuthError) -> AuthenticationError {
    if matches!(error, AuthError::AuthServiceUnavailable) {
        AuthenticationError::unavailable("authentication service unavailable")
    } else {
        AuthenticationError::invalid_credential("invalid bearer credential")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agql_auth::{HierarchicalScopeMatch, HierarchicalScopeOptions, LegacyScopeClaims};
    use jsonwebtoken::{Algorithm, EncodingKey, Header, encode, jwk::Jwk};
    use serde_json::json;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use crate::jwt::tests::RSA_PRIVATE_KEY;

    #[test]
    fn hierarchical_adapter_refuses_syntax_inside_template_values() {
        assert!(AgqlScopeMatcher::hierarchical(HierarchicalScopeMatch::with_defaults()).is_ok());
        for options in [
            HierarchicalScopeOptions::default().with_separator('-'),
            HierarchicalScopeOptions::default().with_separator('_'),
            HierarchicalScopeOptions::default().with_separator('a'),
            HierarchicalScopeOptions::default().with_wildcard("any"),
            HierarchicalScopeOptions::default().with_wildcard("_"),
        ] {
            let Ok(matcher) = HierarchicalScopeMatch::new(options.clone()) else {
                continue;
            };
            let error = AgqlScopeMatcher::hierarchical(matcher).unwrap_err();
            assert_eq!(
                error.kind(),
                crate::RouterErrorKind::InvalidConfiguration,
                "{options:?}"
            );
        }
        // Each refused shape is constructible, so the adapter is what refuses it.
        assert!(
            HierarchicalScopeMatch::new(HierarchicalScopeOptions::default().with_separator('-'))
                .is_ok()
        );
    }

    #[test]
    fn hierarchical_adapter_refuses_embedded_exact_only_wildcards() {
        for (wildcard, pattern) in [
            ("*", "records*"),
            ("*", "*records"),
            ("*", "records*archive*"),
            ("**", "records.***"),
        ] {
            let matcher = HierarchicalScopeMatch::new(
                HierarchicalScopeOptions::default()
                    .with_wildcard(wildcard)
                    .with_super_scopes(["root.admin"])
                    .with_exact_only_scope_patterns([pattern]),
            )
            .unwrap();
            let error = AgqlScopeMatcher::hierarchical(matcher).unwrap_err();
            assert_eq!(error.kind(), RouterErrorKind::InvalidConfiguration);
            let message = error.to_string();
            assert!(message.contains(&format!("entry {pattern:?} embeds wildcard {wildcard:?}")));
            assert!(message.contains(&format!("`records.{wildcard}`")));
        }
    }

    #[test]
    fn hierarchical_adapter_refuses_wildcard_containing_separator() {
        assert!(
            HierarchicalScopeMatch::new(HierarchicalScopeOptions::default().with_wildcard("*.*"))
                .is_err()
        );
        let error = validate_hierarchical_syntax('.', "*.*").unwrap_err();
        assert_eq!(error.kind(), RouterErrorKind::InvalidConfiguration);
        assert!(
            error
                .to_string()
                .contains("wildcard must not contain the separator")
        );
    }

    #[test]
    fn hierarchical_adapter_preserves_whole_segment_exact_only_policy() {
        let matcher = HierarchicalScopeMatch::new(
            HierarchicalScopeOptions::default()
                .with_super_scopes(["root.admin"])
                .with_exact_only_scope_patterns(["records.*"]),
        )
        .unwrap();
        let matcher = AgqlScopeMatcher::hierarchical(matcher).unwrap();
        let required = "records.archive.read";
        assert!(matcher.matches(required, required));
        assert!(!matcher.matches("records.*", required));
        assert!(!matcher.matches("root.admin", required));
        assert!(matcher.matches("root.admin", "reports.read"));
    }

    #[test]
    fn pinned_validator_adapter_preserves_scope_migration_and_matcher_semantics() {
        let signing_key = EncodingKey::from_rsa_pem(RSA_PRIVATE_KEY.as_bytes()).unwrap();
        let mut jwk = Jwk::from_encoding_key(&signing_key, Algorithm::RS256).unwrap();
        jwk.common.key_id = Some("agql-key".to_owned());
        let jwks_json = serde_json::to_string(&json!({"keys": [jwk]})).unwrap();
        let strict_validator = Arc::new(
            AccessTokenValidator::builder()
                .issuer("https://issuer.test")
                .audience("graphql-router")
                .jwks_json(jwks_json.clone())
                .scope_matcher(Arc::new(HierarchicalScopeMatch::with_defaults()))
                .legacy_scope_claims(LegacyScopeClaims::Reject)
                .build()
                .unwrap(),
        );
        let strict = AgqlAuthenticationProvider::new(strict_validator);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let standard = signed_token(
            &signing_key,
            json!({
                "sub": "agql-user", "sid": "67e55044-10b1-426f-9247-bb680e5fe0c8",
                "typ": "access", "purpose": "access_token", "roles": [], "iss": "https://issuer.test", "aud": "graphql-router",
                "iat": now, "exp": now + 60, "scope": "products.*"
            }),
        );
        let principal = strict.authenticate_bearer(&standard).unwrap();
        assert_eq!(principal.subject(), "agql-user");
        assert_eq!(principal.scopes(), &["products.*".to_owned()]);
        assert!(
            strict
                .scope_matcher()
                .matches("products.*", "products.7.read")
        );

        let legacy = signed_token(
            &signing_key,
            json!({
                "sub": "agql-user", "sid": "67e55044-10b1-426f-9247-bb680e5fe0c8",
                "typ": "access", "purpose": "access_token", "roles": [], "scopes": ["products.read"],
                "iss": "https://issuer.test", "aud": "graphql-router",
                "iat": now, "exp": now + 60
            }),
        );
        assert!(strict.authenticate_bearer(&legacy).is_err());
        let migrating_validator = Arc::new(
            AccessTokenValidator::builder()
                .issuer("https://issuer.test")
                .audience("graphql-router")
                .jwks_json(jwks_json)
                .legacy_scope_claims(LegacyScopeClaims::Accept)
                .build()
                .unwrap(),
        );
        let migrating = AgqlAuthenticationProvider::new(migrating_validator);
        assert_eq!(
            migrating.authenticate_bearer(&legacy).unwrap().scopes(),
            &["products.read".to_owned()]
        );
        let conflict = signed_token(
            &signing_key,
            json!({
                "sub": "agql-user", "sid": "67e55044-10b1-426f-9247-bb680e5fe0c8",
                "typ": "access", "purpose": "access_token", "roles": [], "scopes": [], "scope": "products.read",
                "iss": "https://issuer.test", "aud": "graphql-router",
                "iat": now, "exp": now + 60
            }),
        );
        assert!(migrating.authenticate_bearer(&conflict).is_err());
        assert_eq!(
            migrating.authenticate_bearer("invalid").unwrap_err().kind(),
            crate::AuthenticationErrorKind::InvalidCredential
        );
        assert!(
            principal
                .expires_at()
                .is_some_and(|expiry| expiry > SystemTime::now() + Duration::from_secs(30))
        );
    }

    #[test]
    fn injected_validator_clock_preserves_subscription_lifetime_and_nanoseconds() {
        let signing_key = EncodingKey::from_rsa_pem(RSA_PRIVATE_KEY.as_bytes()).unwrap();
        let mut jwk = Jwk::from_encoding_key(&signing_key, Algorithm::RS256).unwrap();
        jwk.common.key_id = Some("agql-key".to_owned());
        let jwks = serde_json::to_string(&json!({"keys": [jwk]})).unwrap();
        // Both epochs differ substantially from the system clock. No wall-time
        // sleeps or real services participate in this regression.
        for seconds in [1_600_000_000, 4_102_444_800] {
            let now = time::OffsetDateTime::from_unix_timestamp(seconds)
                .unwrap()
                .replace_nanosecond(123_456_789)
                .unwrap();
            let clock = Arc::new(agql_auth::FixedClock::new(now));
            let validator = Arc::new(
                AccessTokenValidator::builder()
                    .issuer("https://issuer.test")
                    .audience("graphql-router")
                    .jwks_json(jwks.clone())
                    .clock(clock.clone())
                    .build()
                    .unwrap(),
            );
            let provider = AgqlAuthenticationProvider::new(validator);
            let token = signed_token(
                &signing_key,
                json!({
                    "sub": "clock-user", "sid": "67e55044-10b1-426f-9247-bb680e5fe0c8",
                    "typ": "access", "purpose": "access_token", "roles": [], "iss": "https://issuer.test", "aud": "graphql-router",
                    "iat": seconds, "exp": seconds + 60, "scope": "products.read"
                }),
            );
            let principal = provider.authenticate_bearer(&token).unwrap();
            let expected_now = UNIX_EPOCH
                .checked_add(Duration::new(u64::try_from(seconds).unwrap(), 123_456_789))
                .unwrap();
            assert_eq!(provider.current_time().unwrap(), expected_now);
            // These are the exact expiry/current-time inputs used by the
            // WebSocket admission check and expiry scheduler.
            assert_eq!(
                principal
                    .expires_at()
                    .unwrap()
                    .duration_since(provider.current_time().unwrap())
                    .unwrap(),
                Duration::new(59, 876_543_211)
            );
            clock.advance_seconds(10);
            assert_eq!(
                principal
                    .expires_at()
                    .unwrap()
                    .duration_since(provider.current_time().unwrap())
                    .unwrap(),
                Duration::new(49, 876_543_211)
            );
        }
    }

    #[test]
    fn adapter_samples_validator_clock_once_per_time_decision() {
        #[derive(Debug)]
        struct CountingClock {
            reads: std::sync::atomic::AtomicUsize,
            now: time::OffsetDateTime,
        }
        impl agql_auth::Clock for CountingClock {
            fn now(&self) -> time::OffsetDateTime {
                self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                self.now
            }
        }
        let signing_key = EncodingKey::from_rsa_pem(RSA_PRIVATE_KEY.as_bytes()).unwrap();
        let mut jwk = Jwk::from_encoding_key(&signing_key, Algorithm::RS256).unwrap();
        jwk.common.key_id = Some("agql-key".to_owned());
        let clock = Arc::new(CountingClock {
            reads: std::sync::atomic::AtomicUsize::new(0),
            now: time::OffsetDateTime::from_unix_timestamp(1_600_000_000).unwrap(),
        });
        let validator = Arc::new(
            AccessTokenValidator::builder()
                .issuer("https://issuer.test")
                .audience("graphql-router")
                .jwks_json(serde_json::to_string(&json!({"keys": [jwk]})).unwrap())
                .clock(clock.clone())
                .build()
                .unwrap(),
        );
        let provider = AgqlAuthenticationProvider::new(validator);
        clock.reads.store(0, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            provider.current_time().unwrap(),
            UNIX_EPOCH + Duration::from_secs(1_600_000_000)
        );
        assert_eq!(clock.reads.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn checked_time_conversion_preserves_signed_precision_and_rejects_overflow() {
        assert_eq!(
            checked_system_time(1_123_456_789).unwrap(),
            UNIX_EPOCH + Duration::new(1, 123_456_789)
        );
        // A platform without pre-epoch SystemTime support must return a safe
        // unavailable error rather than panic or silently use another clock.
        match UNIX_EPOCH.checked_sub(Duration::new(1, 123_456_789)) {
            Some(expected) => assert_eq!(checked_system_time(-1_123_456_789).unwrap(), expected),
            None => assert_eq!(
                checked_system_time(-1_123_456_789).unwrap_err().kind(),
                crate::AuthenticationErrorKind::Unavailable
            ),
        }
        for unsupported in [i128::MIN, i128::MAX] {
            assert_eq!(
                checked_system_time(unsupported).unwrap_err().kind(),
                crate::AuthenticationErrorKind::Unavailable
            );
        }
    }

    /// Signs `claims` under a hand-written header with `extra` members, so a
    /// test can send `crit` spellings the JWT library would not write.
    fn signed_token_with_header(
        key: &EncodingKey,
        extra: &str,
        claims: &serde_json::Value,
    ) -> String {
        use base64::Engine as _;
        let encode = |text: String| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(text);
        let message = format!(
            "{}.{}",
            encode(format!(
                r#"{{"typ":"JWT","alg":"RS256","kid":"agql-key"{extra}}}"#
            )),
            encode(claims.to_string())
        );
        let signature =
            jsonwebtoken::crypto::sign(message.as_bytes(), key, Algorithm::RS256).unwrap();
        format!("{message}.{signature}")
    }

    /// Review finding on #784: the pinned validator accepted an RS256 token
    /// with `crit`. The adapter refuses every `crit` member first.
    #[test]
    fn adapter_refuses_any_critical_header_before_the_validator() {
        let signing_key = EncodingKey::from_rsa_pem(RSA_PRIVATE_KEY.as_bytes()).unwrap();
        let mut jwk = Jwk::from_encoding_key(&signing_key, Algorithm::RS256).unwrap();
        jwk.common.key_id = Some("agql-key".to_owned());
        let validator = Arc::new(
            AccessTokenValidator::builder()
                .issuer("https://issuer.test")
                .audience("graphql-router")
                .jwks_json(serde_json::to_string(&json!({"keys": [jwk]})).unwrap())
                .build()
                .unwrap(),
        );
        let provider = AgqlAuthenticationProvider::new(validator);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let claims = json!({
            "sub": "agql-user", "sid": "67e55044-10b1-426f-9247-bb680e5fe0c8",
            "typ": "access", "purpose": "access_token", "roles": [], "iss": "https://issuer.test", "aud": "graphql-router",
            "iat": now, "exp": now + 60, "scope": "products.read"
        });
        // The hand-written header is otherwise accepted.
        let control = signed_token_with_header(&signing_key, "", &claims);
        assert_eq!(
            provider.authenticate_bearer(&control).unwrap().subject(),
            "agql-user"
        );
        // A small filler member is accepted; one over the protected-header
        // cap is refused before the validator decodes it.
        let padded = signed_token_with_header(&signing_key, r#","pad":"ppp""#, &claims);
        assert!(provider.authenticate_bearer(&padded).is_ok());
        let oversized = format!(r#","pad":"{}""#, "p".repeat(256 * 1024));
        for crit in [
            r#","crit":["exp"]"#,
            r#","crit":[]"#,
            r#","crit":null"#,
            r#","b64":false,"crit":["b64"]"#,
            oversized.as_str(),
        ] {
            let token = signed_token_with_header(&signing_key, crit, &claims);
            assert_eq!(
                provider.authenticate_bearer(&token).unwrap_err().kind(),
                crate::AuthenticationErrorKind::InvalidCredential,
                "{}",
                &crit[..crit.len().min(40)]
            );
        }
    }

    #[test]
    fn accepted_audiences_enforces_disjoint_admin_and_token_audience() {
        let signing_key = EncodingKey::from_rsa_pem(RSA_PRIVATE_KEY.as_bytes()).unwrap();
        let mut jwk = Jwk::from_encoding_key(&signing_key, Algorithm::RS256).unwrap();
        jwk.common.key_id = Some("agql-key".to_owned());
        let jwks = serde_json::to_string(&json!({"keys": [jwk]})).unwrap();

        let make_validator = |audiences: &[&str]| {
            Arc::new(
                AccessTokenValidator::builder()
                    .issuer("https://issuer.test")
                    .audiences(audiences.iter().copied())
                    .jwks_json(&jwks)
                    .build()
                    .unwrap(),
            )
        };

        // Empty or blank audience lists are rejected.
        assert_eq!(
            AgqlAuthenticationProvider::new(make_validator(&["public"]))
                .with_accepted_audiences(Vec::<String>::new())
                .unwrap_err()
                .kind(),
            RouterErrorKind::InvalidConfiguration
        );
        assert_eq!(
            AgqlAuthenticationProvider::new(make_validator(&["public"]))
                .with_accepted_audiences(["   "])
                .unwrap_err()
                .kind(),
            RouterErrorKind::InvalidConfiguration
        );

        let public = Arc::new(
            AgqlAuthenticationProvider::new(make_validator(&["public-api", "shared"]))
                .with_accepted_audiences(["public-api"])
                .unwrap(),
        );
        let overlapping_admin = Arc::new(
            AgqlAuthenticationProvider::new(make_validator(&["public-api"]))
                .with_accepted_audiences(["public-api"])
                .unwrap(),
        );
        let disjoint_admin = Arc::new(
            AgqlAuthenticationProvider::new(make_validator(&["router-admin"]))
                .with_accepted_audiences(["router-admin"])
                .unwrap(),
        );

        assert_eq!(
            public.accepted_audiences(),
            Some(["public-api".to_owned()].as_slice())
        );

        let router_between = |public: Arc<dyn AuthenticationProvider>,
                              admin: crate::AdminConfig| {
            crate::RouterConfig::new("127.0.0.1:4000".parse().unwrap())
                .with_authentication_provider(public)
                .with_subgraph(
                    crate::StaticSubgraph::new(
                        "products",
                        "http://127.0.0.1:4100/graphql",
                        "http://127.0.0.1:4100/sdl",
                    )
                    .with_protocol_url("http://127.0.0.1:4100/.well-known/graphql-router"),
                )
                .with_admin(admin)
        };
        let admin_config = |admin: Arc<dyn AuthenticationProvider>| {
            crate::AdminConfig::new(
                "127.0.0.1:4001".parse().unwrap(),
                crate::NetworkPolicy::new(),
            )
            .with_authentication_provider(admin)
        };
        let router_with = |admin: Arc<dyn AuthenticationProvider>| {
            router_between(public.clone(), admin_config(admin))
        };
        assert_eq!(
            router_with(overlapping_admin)
                .validate()
                .unwrap_err()
                .kind(),
            RouterErrorKind::InvalidConfiguration
        );
        assert!(router_with(disjoint_admin.clone()).validate().is_ok());

        // Without declared audiences, two separate providers whose validators
        // share an audience cannot be told apart, so startup fails closed.
        let undeclared = |audiences: &[&str]| -> Arc<dyn AuthenticationProvider> {
            Arc::new(AgqlAuthenticationProvider::new(make_validator(audiences)))
        };
        for (public_provider, admin_provider) in [
            (undeclared(&["public-api"]), undeclared(&["public-api"])),
            (undeclared(&["public-api"]), disjoint_admin.clone()),
            (
                public.clone() as Arc<dyn AuthenticationProvider>,
                undeclared(&["router-admin"]),
            ),
        ] {
            let error = router_between(public_provider, admin_config(admin_provider))
                .validate()
                .unwrap_err();
            assert_eq!(error.kind(), RouterErrorKind::InvalidConfiguration);
            assert!(
                error
                    .to_string()
                    .contains("report their accepted audiences"),
                "{error}"
            );
        }
        // The explicit opt-out leaves separation to the host's validators.
        assert!(
            router_between(
                undeclared(&["public-api"]),
                admin_config(undeclared(&["router-admin"]))
                    .allow_unverified_audience_separation(true),
            )
            .validate()
            .is_ok()
        );

        // Even though the underlying validator accepts "shared", the provider
        // only accepts its declared "public-api" audience.
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let allowed_token = signed_token(
            &signing_key,
            json!({
                "sub": "agql-user", "sid": "67e55044-10b1-426f-9247-bb680e5fe0c8",
                "typ": "access", "purpose": "access_token", "roles": [],
                "iss": "https://issuer.test", "aud": "public-api",
                "iat": now, "exp": now + 60, "scope": "products.read"
            }),
        );
        assert!(public.authenticate_bearer(&allowed_token).is_ok());

        let disallowed_token = signed_token(
            &signing_key,
            json!({
                "sub": "agql-user", "sid": "67e55044-10b1-426f-9247-bb680e5fe0c8",
                "typ": "access", "purpose": "access_token", "roles": [],
                "iss": "https://issuer.test", "aud": "shared",
                "iat": now, "exp": now + 60, "scope": "products.read"
            }),
        );
        assert_eq!(
            public
                .authenticate_bearer(&disallowed_token)
                .unwrap_err()
                .kind(),
            crate::AuthenticationErrorKind::InvalidCredential
        );
    }

    fn signed_token(key: &EncodingKey, claims: serde_json::Value) -> String {
        signed_token_with_alg_and_kid(key, Algorithm::RS256, "agql-key", claims)
    }

    fn signed_token_with_alg_and_kid(
        key: &EncodingKey,
        alg: Algorithm,
        kid: &str,
        claims: serde_json::Value,
    ) -> String {
        let mut header = Header::new(alg);
        header.kid = Some(kid.to_owned());
        encode(&header, &claims, key).unwrap()
    }

    #[test]
    fn rotating_jwks_validator_handles_mixed_akp_rotation_and_configured_algorithms() {
        let signing_key = EncodingKey::from_rsa_pem(RSA_PRIVATE_KEY.as_bytes()).unwrap();
        let mut rs256_jwk = Jwk::from_encoding_key(&signing_key, Algorithm::RS256).unwrap();
        rs256_jwk.common.key_id = Some("rsa-1".to_owned());
        let akp_jwk = json!({
            "kty": "AKP",
            "alg": "ML-DSA-65",
            "use": "sig",
            "kid": "mldsa-1",
            "pub": "A".repeat(2_603),
        });
        let initial_mixed = serde_json::to_string(&json!({
            "keys": [rs256_jwk, akp_jwk],
        }))
        .unwrap();
        let clock = Arc::new(agql_auth::FixedClock::new(
            time::OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap(),
        ));
        let rotating = Arc::new(
            agql_auth::RotatingJwksKeySet::with_clock(
                &initial_mixed,
                agql_auth::KeyRefreshPolicy::default(),
                clock.clone(),
            )
            .unwrap(),
        );
        let validator = Arc::new(
            AccessTokenValidator::builder()
                .issuer("https://issuer.test")
                .audience("graphql-router")
                .key_resolver(rotating.clone())
                .allowed_algorithms([
                    agql_auth::JwsAlgorithm::Rs256,
                    agql_auth::JwsAlgorithm::Rs384,
                ])
                .clock(clock)
                .build()
                .unwrap(),
        );
        let provider = AgqlAuthenticationProvider::new(validator);
        let rs256_claims = json!({
            "sub": "agql-user",
            "sid": "67e55044-10b1-426f-9247-bb680e5fe0c8",
            "typ": "access",
            "purpose": "access_token",
            "roles": [],
            "iss": "https://issuer.test",
            "aud": "graphql-router",
            "iat": 1_700_000_000,
            "exp": 1_700_000_060,
            "scope": "products.read",
        });
        let rs256_token = signed_token_with_alg_and_kid(
            &signing_key,
            Algorithm::RS256,
            "rsa-1",
            rs256_claims.clone(),
        );
        assert_eq!(
            provider
                .authenticate_bearer(&rs256_token)
                .unwrap()
                .subject(),
            "agql-user"
        );

        // Rotate atomically to an RS384 key beside an AKP rotation key.
        let mut rs384_jwk = Jwk::from_encoding_key(&signing_key, Algorithm::RS384).unwrap();
        rs384_jwk.common.key_id = Some("rsa-2".to_owned());
        let rotated_mixed = serde_json::to_string(&json!({
            "keys": [rs384_jwk, akp_jwk],
        }))
        .unwrap();
        rotating.replace_jwks(&rotated_mixed).unwrap();

        // The retired RS256 key is refused and the rotated RS384 key verifies.
        assert_eq!(
            provider
                .authenticate_bearer(&rs256_token)
                .unwrap_err()
                .kind(),
            crate::AuthenticationErrorKind::InvalidCredential
        );
        let rs384_token =
            signed_token_with_alg_and_kid(&signing_key, Algorithm::RS384, "rsa-2", rs256_claims);
        assert_eq!(
            provider
                .authenticate_bearer(&rs384_token)
                .unwrap()
                .subject(),
            "agql-user"
        );
    }

    #[cfg(feature = "pqc")]
    #[test]
    fn rotating_jwks_validator_authenticates_ml_dsa_65_and_rs256_across_mixed_jwks() {
        use std::future::Future;
        use std::pin::Pin;

        #[derive(Default)]
        struct NoopStore;

        impl agql_auth::UserStore for NoopStore {
            fn find_user_by_principal<'life0, 'life1, 'async_trait>(
                &'life0 self,
                _principal: &'life1 str,
            ) -> Pin<
                Box<
                    dyn Future<Output = agql_auth::AuthResult<Option<agql_auth::StoredUser>>>
                        + Send
                        + 'async_trait,
                >,
            >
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
            ) -> Pin<
                Box<
                    dyn Future<Output = agql_auth::AuthResult<Option<agql_auth::StoredUser>>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                'life1: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async { Ok(None) })
            }
        }

        impl agql_auth::RefreshTokenStore for NoopStore {
            fn insert_refresh_token<'life0, 'async_trait>(
                &'life0 self,
                _token: agql_auth::StoredRefreshToken,
            ) -> Pin<Box<dyn Future<Output = agql_auth::AuthResult<()>> + Send + 'async_trait>>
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
                Box<
                    dyn Future<
                            Output = agql_auth::AuthResult<Option<agql_auth::StoredRefreshToken>>,
                        > + Send
                        + 'async_trait,
                >,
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
                _reason: agql_auth::RefreshTokenRevocationReason,
            ) -> Pin<Box<dyn Future<Output = agql_auth::AuthResult<()>> + Send + 'async_trait>>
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
                _reason: agql_auth::RefreshTokenRevocationReason,
            ) -> Pin<Box<dyn Future<Output = agql_auth::AuthResult<()>> + Send + 'async_trait>>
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
                _reason: agql_auth::RefreshTokenRevocationReason,
            ) -> Pin<Box<dyn Future<Output = agql_auth::AuthResult<u64>> + Send + 'async_trait>>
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
                _replacement: agql_auth::StoredRefreshToken,
                _rotated_at: time::OffsetDateTime,
                _replaced_by_ip: Option<String>,
                _replaced_by_user_agent: Option<String>,
            ) -> Pin<Box<dyn Future<Output = agql_auth::AuthResult<bool>> + Send + 'async_trait>>
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async { Ok(false) })
            }
        }

        let now = time::OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap();
        let clock = Arc::new(agql_auth::FixedClock::new(now));
        let store = Arc::new(NoopStore);
        let ml_dsa_service = agql_auth::AuthService::new(
            agql_auth::AuthConfig::from_jwt_signing(
                agql_auth::JwtSigningConfig::generate_ml_dsa(
                    agql_auth::MlDsaParameterSet::MlDsa65,
                    "mldsa-rot-1",
                )
                .unwrap(),
            )
            .with_issuer("https://issuer.test")
            .with_audience("graphql-router"),
            store.clone(),
            store,
        )
        .unwrap()
        .with_clock(clock.clone());
        let akp_jwk = ml_dsa_service.jwks().unwrap()["keys"][0].clone();

        let signing_key = EncodingKey::from_rsa_pem(RSA_PRIVATE_KEY.as_bytes()).unwrap();
        let mut rs256_jwk = Jwk::from_encoding_key(&signing_key, Algorithm::RS256).unwrap();
        rs256_jwk.common.key_id = Some("rsa-1".to_owned());

        let mixed = serde_json::to_string(&json!({
            "keys": [rs256_jwk, akp_jwk],
        }))
        .unwrap();
        let rotating = Arc::new(
            agql_auth::RotatingJwksKeySet::with_clock(
                &mixed,
                agql_auth::KeyRefreshPolicy::default(),
                clock.clone(),
            )
            .unwrap(),
        );
        let validator = Arc::new(
            AccessTokenValidator::builder()
                .issuer("https://issuer.test")
                .audience("graphql-router")
                .key_resolver(rotating)
                .allowed_algorithms([
                    agql_auth::JwsAlgorithm::Rs256,
                    agql_auth::JwsAlgorithm::MlDsa65,
                ])
                .clock(clock)
                .build()
                .unwrap(),
        );
        let provider = AgqlAuthenticationProvider::new(validator);

        let rs256_token = signed_token_with_alg_and_kid(
            &signing_key,
            Algorithm::RS256,
            "rsa-1",
            json!({
                "sub": "classical-user",
                "sid": "67e55044-10b1-426f-9247-bb680e5fe0c8",
                "typ": "access",
                "purpose": "access_token",
                "roles": [],
                "iss": "https://issuer.test",
                "aud": "graphql-router",
                "iat": 1_700_000_000,
                "exp": 1_700_000_060,
                "scope": "products.read",
            }),
        );
        let ml_dsa_token = ml_dsa_service
            .issue_access_token_only(agql_auth::AccessTokenOnlyRequest::new(
                "pq-user",
                vec![],
                vec!["products.write".to_owned()],
                agql_auth::SessionContext::default(),
            ))
            .unwrap()
            .access_token;

        assert_eq!(
            provider
                .authenticate_bearer(&rs256_token)
                .unwrap()
                .subject(),
            "classical-user"
        );
        let pq_principal = provider.authenticate_bearer(&ml_dsa_token).unwrap();
        assert_eq!(pq_principal.subject(), "pq-user");
        assert_eq!(pq_principal.scopes(), &["products.write"]);
    }

    #[test]
    fn adapter_accepts_16kb_bearer_token_and_rejects_tokens_over_ceiling() {
        let signing_key = EncodingKey::from_rsa_pem(RSA_PRIVATE_KEY.as_bytes()).unwrap();
        let mut jwk = Jwk::from_encoding_key(&signing_key, Algorithm::RS256).unwrap();
        jwk.common.key_id = Some("agql-key".to_owned());
        let validator = Arc::new(
            AccessTokenValidator::builder()
                .issuer("https://issuer.test")
                .audience("graphql-router")
                .jwks_json(serde_json::to_string(&json!({"keys": [jwk]})).unwrap())
                .build()
                .unwrap(),
        );
        let provider = AgqlAuthenticationProvider::new(validator);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();

        // Build a valid ~16 KiB JWT (representing PQ-sized bearer tokens + claims).
        let token_16k = signed_token(
            &signing_key,
            json!({
                "sub": "agql-user",
                "sid": "67e55044-10b1-426f-9247-bb680e5fe0c8",
                "typ": "access",
                "purpose": "access_token",
                "roles": [],
                "iss": "https://issuer.test",
                "aud": "graphql-router",
                "iat": now,
                "exp": now + 60,
                "scope": "products.read",
                "pq_pad": "x".repeat(11_500),
            }),
        );
        assert!(
            token_16k.len() >= 15 * 1024 && token_16k.len() <= crate::jwt::MAX_BEARER_TOKEN_BYTES,
            "expected ~16 KiB token, got {} bytes",
            token_16k.len()
        );
        assert_eq!(
            provider.authenticate_bearer(&token_16k).unwrap().subject(),
            "agql-user"
        );

        // A token exceeding MAX_BEARER_TOKEN_BYTES fails closed before verification.
        let oversized = signed_token(
            &signing_key,
            json!({
                "sub": "agql-user",
                "sid": "67e55044-10b1-426f-9247-bb680e5fe0c8",
                "typ": "access",
                "purpose": "access_token",
                "roles": [],
                "iss": "https://issuer.test",
                "aud": "graphql-router",
                "iat": now,
                "exp": now + 60,
                "scope": "products.read",
                "pq_pad": "x".repeat(crate::jwt::MAX_BEARER_TOKEN_BYTES),
            }),
        );
        assert!(oversized.len() > crate::jwt::MAX_BEARER_TOKEN_BYTES);
        assert_eq!(
            provider.authenticate_bearer(&oversized).unwrap_err().kind(),
            crate::AuthenticationErrorKind::InvalidCredential
        );
    }

    /// Bounded adapter properties (#725, #726). The pinned `agql-auth`
    /// validator and matcher are external; these cover only the router's
    /// adapter code around them.
    mod adapter_properties {
        use super::*;
        use agql_auth::HierarchicalScopeOptions;
        use proptest::prelude::*;
        use proptest::test_runner::{Config, FileFailurePersistence, RngSeed};

        fn config(cases: u32, seed: u64) -> Config {
            let env_u64 = |name: &str| {
                std::env::var(name)
                    .ok()
                    .and_then(|value| value.parse().ok())
            };
            Config {
                cases: env_u64("PROPTEST_CASES").map_or(cases, |value| value as u32),
                rng_seed: RngSeed::Fixed(env_u64("PROPTEST_RNG_SEED").unwrap_or(seed)),
                source_file: Some(file!()),
                failure_persistence: Some(Box::new(FileFailurePersistence::WithSource(
                    "regressions",
                ))),
                ..Config::default()
            }
        }

        fn syntax_char() -> impl Strategy<Value = char> {
            prop_oneof![
                3 => proptest::sample::select(vec![
                    '.', ':', '/', '*', '#', '+', '-', '_', 'a', 'Z', '0', ' ', '\u{ff0e}',
                ]),
                1 => any::<char>(),
            ]
        }

        proptest! {
            #![proptest_config(config(1024, 0x7260_0101))]

            #[test]
            fn validated_expiry_times_convert_exactly_or_fail_closed(nanos in any::<i128>()) {
                if let Ok(time) = checked_system_time(nanos) {
                    let back = match time.duration_since(UNIX_EPOCH) {
                        Ok(after) => i128::try_from(after.as_nanos()).unwrap(),
                        Err(before) => -i128::try_from(before.duration().as_nanos()).unwrap(),
                    };
                    prop_assert_eq!(back, nanos);
                }
            }

            #[test]
            fn accepted_hierarchical_syntax_never_occurs_inside_a_template_value(
                separator in syntax_char(),
                wildcard in proptest::collection::vec(syntax_char(), 0..3),
                value in "[A-Za-z0-9_-]{1,16}",
                granted in "[A-Za-z0-9_-]{1,16}",
            ) {
                let wildcard: String = wildcard.into_iter().collect();
                let accepted = validate_hierarchical_syntax(separator, &wildcard).is_ok();
                prop_assert_eq!(
                    accepted,
                    !is_plain_scope_character(separator)
                        && !wildcard.chars().all(is_plain_scope_character)
                        && !wildcard.contains(separator)
                );
                if !accepted {
                    return Ok(());
                }
                // A plain value holds neither the separator nor the wildcard.
                prop_assert!(!value.contains(separator) && !value.contains(wildcard.as_str()));
                let options = HierarchicalScopeOptions::default()
                    .with_separator(separator)
                    .with_wildcard(wildcard.clone());
                if let Ok(matcher) = HierarchicalScopeMatch::new(options) {
                    let matcher = AgqlScopeMatcher::hierarchical(matcher).unwrap();
                    let scope = |segment: &str| format!("zones{separator}{segment}{separator}read");
                    // A grant for one plain value never authorizes another.
                    if matcher.matches(&scope(&granted), &scope(&value)) {
                        prop_assert_eq!(&granted, &value);
                    }
                }
            }
        }
    }
}
