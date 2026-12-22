use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Read,
    net::SocketAddr,
    path::Path,
    sync::Arc,
    time::Duration,
};

use serde::Deserialize;

#[cfg(feature = "auth-agql")]
use agql_auth::{HierarchicalScopeMatch, HierarchicalScopeOptions};

#[cfg(feature = "auth-agql")]
use crate::AgqlScopeMatcher;
use crate::{
    AdminConfig, AuthenticationProvider, ByteRoute, ExactScopeMatcher, JwksAuthenticationConfig,
    JwksAuthenticationProvider, JwsAlgorithm, LegacyScopeClaims, NetworkCidr, NetworkPolicy,
    NodeLookupConfig, RequestLimits, RoleScopeCatalogueConfig, RouterConfig, RouterError,
    RouterErrorKind, RouterLogLevel, RouterTelemetryConfig, StaticSubgraph, SubgraphErrorLogConfig,
    SubgraphErrorMasking, SubscriptionConfig, TrustedSubgraph,
};

const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
const PUBLIC_LISTENER_ENV: &str = "GRAPHQL_ORM_ROUTER_LISTENER";
const ADMIN_LISTENER_ENV: &str = "GRAPHQL_ORM_ROUTER_ADMIN_LISTENER";

/// Strict JSON configuration consumed by the standalone router executable.
///
/// Unknown fields are rejected. Header values are never accepted directly;
/// configuration names environment variables from which secrets are loaded.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RouterFileConfig {
    listener: SocketAddr,
    #[serde(default = "default_graphql_path")]
    graphql_path: String,
    #[serde(default)]
    anonymous_development: bool,
    #[serde(default)]
    introspection: bool,
    #[serde(default)]
    refusal_outcome: bool,
    #[serde(default)]
    mask_subgraph_errors: FileSubgraphErrorMasking,
    #[serde(default)]
    subgraph_error_code_allowlist: BTreeSet<String>,
    #[serde(default)]
    subgraph_error_logging: SubgraphErrorLogConfig,
    #[serde(default)]
    allow_plaintext_http: bool,
    #[serde(default)]
    use_environment_proxy: bool,
    authentication: Option<FileAuthentication>,
    scope_matcher: Option<FileScopeMatcher>,
    subgraphs: Vec<FileSubgraph>,
    #[serde(default)]
    forwarded_headers: Vec<String>,
    schema_fetch_timeout_ms: Option<u64>,
    max_sdl_bytes: Option<usize>,
    max_descriptor_bytes: Option<usize>,
    max_extension_payload_bytes: Option<usize>,
    schema_poll_interval_ms: Option<u64>,
    schema_refresh_attempts: Option<usize>,
    schema_refresh_retry_delay_ms: Option<u64>,
    request_limits: Option<FileRequestLimits>,
    subscriptions: Option<FileSubscriptions>,
    admin: Option<FileAdmin>,
    telemetry: Option<FileTelemetry>,
    graceful_shutdown_timeout_seconds: Option<u64>,
    #[serde(default)]
    operation_deadlines: Vec<crate::OperationDeadline>,
    max_operation_deadline_ms: Option<u64>,
    public_request_timeout_ms: Option<u64>,
    subgraph_request_timeout_ms: Option<u64>,
    max_subgraph_connections_per_host: Option<usize>,
    node_lookup: Option<FileNodeLookup>,
    persisted_documents: Option<FilePersistedDocuments>,
    #[serde(default)]
    byte_routes: Vec<FileByteRoute>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum FileSubgraphErrorMasking {
    #[default]
    All,
    None,
    AllowlistByCode,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FilePersistedDocuments {
    path: std::path::PathBuf,
    strict: bool,
}

impl RouterFileConfig {
    /// Parses a strict JSON document without reading environment secrets.
    pub fn from_json(json: &str) -> Result<Self, RouterError> {
        if json.len() as u64 > MAX_CONFIG_BYTES {
            return Err(invalid("router configuration exceeds 1 MiB"));
        }
        serde_json::from_str(json)
            .map_err(|error| invalid(format!("router configuration is invalid: {error}")))
    }

    /// Reads and parses a bounded strict JSON configuration file.
    pub fn load_json(path: impl AsRef<Path>) -> Result<Self, RouterError> {
        let file = File::open(path.as_ref())
            .map_err(|_| invalid("failed to open router configuration file"))?;
        let mut bytes = Vec::new();
        file.take(MAX_CONFIG_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| invalid("failed to read router configuration file"))?;
        if bytes.len() as u64 > MAX_CONFIG_BYTES {
            return Err(invalid("router configuration exceeds 1 MiB"));
        }
        let json = std::str::from_utf8(&bytes)
            .map_err(|_| invalid("router configuration is not UTF-8"))?;
        Self::from_json(json)
    }

    /// Resolves explicitly named environment secrets and listener overrides,
    /// then constructs the same validated programmatic configuration surface.
    pub fn into_router_config(self) -> Result<RouterConfig, RouterError> {
        self.into_router_config_with(read_environment)
    }

    fn into_router_config_with(
        self,
        environment: impl Fn(&str) -> Result<Option<String>, RouterError>,
    ) -> Result<RouterConfig, RouterError> {
        if !self.subgraph_error_code_allowlist.is_empty()
            && !matches!(
                self.mask_subgraph_errors,
                FileSubgraphErrorMasking::AllowlistByCode
            )
        {
            return Err(invalid(
                "subgraphErrorCodeAllowlist requires maskSubgraphErrors `allowlist-by-code`",
            ));
        }
        let listener = environment(PUBLIC_LISTENER_ENV)?
            .map(|value| parse_listener(&value, PUBLIC_LISTENER_ENV))
            .transpose()?
            .unwrap_or(self.listener);
        let mut config = RouterConfig::builder(listener)
            .with_graphql_path(self.graphql_path)
            .allow_anonymous_development(self.anonymous_development)
            .with_introspection(self.introspection)
            .with_refusal_outcome(self.refusal_outcome)
            .with_subgraph_error_masking(match self.mask_subgraph_errors {
                FileSubgraphErrorMasking::All => SubgraphErrorMasking::All,
                FileSubgraphErrorMasking::None => SubgraphErrorMasking::None,
                FileSubgraphErrorMasking::AllowlistByCode => {
                    SubgraphErrorMasking::AllowlistByCode {
                        codes: self.subgraph_error_code_allowlist,
                    }
                }
            })
            .with_subgraph_error_logging(self.subgraph_error_logging)
            .allow_plaintext_http(self.allow_plaintext_http)
            .use_environment_proxy(self.use_environment_proxy);
        if let Some(documents) = self.persisted_documents {
            config = if documents.strict {
                config.with_persisted_allow_list(documents.path)
            } else {
                config.with_persisted_ids_or_text(documents.path)
            };
        }
        if let Some(scope_matcher) = self.scope_matcher {
            config = scope_matcher.apply(config)?;
        }
        if let Some(authentication) = self.authentication {
            config = config.with_authentication_provider(authentication.build(&environment)?);
        }
        for subgraph in self.subgraphs {
            let mut value =
                StaticSubgraph::new(subgraph.name, subgraph.graphql_url, subgraph.sdl_url);
            if let Some(url) = subgraph.protocol_url {
                value = value.with_protocol_url(url);
            }
            if let Some(path) = subgraph.subscription_websocket_path {
                value = value.with_subscription_websocket_path(path);
            }
            for (name, value_from_environment) in
                resolve_headers(subgraph.schema_headers_from_env, &environment)?
            {
                value = value.with_schema_header(name, value_from_environment);
            }
            config = config.with_subgraph(value);
        }
        for header in self.forwarded_headers {
            config = config.forward_header(header);
        }
        if let Some(milliseconds) = self.schema_fetch_timeout_ms {
            config = config.with_schema_fetch_timeout(Duration::from_millis(milliseconds));
        }
        if let Some(bytes) = self.max_sdl_bytes {
            config = config.with_max_sdl_bytes(bytes);
        }
        if let Some(bytes) = self.max_descriptor_bytes {
            config = config.with_max_descriptor_bytes(bytes);
        }
        if let Some(bytes) = self.max_extension_payload_bytes {
            config = config.with_max_extension_payload_bytes(bytes);
        }
        if let Some(milliseconds) = self.schema_poll_interval_ms {
            config = config.with_schema_poll_interval(Duration::from_millis(milliseconds));
        }
        if let Some(attempts) = self.schema_refresh_attempts {
            config = config.with_schema_refresh_attempts(attempts);
        }
        if let Some(milliseconds) = self.schema_refresh_retry_delay_ms {
            config = config.with_schema_refresh_retry_delay(Duration::from_millis(milliseconds));
        }
        if let Some(limits) = self.request_limits {
            config = config.with_request_limits(limits.build());
        }
        if let Some(subscriptions) = self.subscriptions {
            config = config.with_subscriptions(subscriptions.build()?);
        }
        if let Some(telemetry) = self.telemetry {
            config = config.with_telemetry(telemetry.build());
        }
        if let Some(seconds) = self.graceful_shutdown_timeout_seconds {
            config = config.with_graceful_shutdown_timeout(Duration::from_secs(seconds));
        }
        for deadline in self.operation_deadlines {
            config = config.with_operation_deadline(deadline);
        }
        if let Some(milliseconds) = self.max_operation_deadline_ms {
            config = config.with_max_operation_deadline(Duration::from_millis(milliseconds));
        }
        if let Some(milliseconds) = self.public_request_timeout_ms {
            config = config.with_public_request_timeout(Duration::from_millis(milliseconds));
        }
        if let Some(milliseconds) = self.subgraph_request_timeout_ms {
            config = config.with_subgraph_request_timeout(Duration::from_millis(milliseconds));
        }
        if let Some(node_lookup) = self.node_lookup {
            let mut lookup = NodeLookupConfig::new();
            if let Some(maximum) = node_lookup.max_nodes {
                lookup = lookup.with_max_nodes(maximum);
            }
            config = config.with_node_lookup(lookup);
        }
        if let Some(maximum) = self.max_subgraph_connections_per_host {
            config = config.with_max_subgraph_connections_per_host(maximum);
        }
        for route in self.byte_routes {
            config = config.with_byte_route(route.build());
        }
        if let Some(admin) = self.admin {
            let listener = environment(ADMIN_LISTENER_ENV)?
                .map(|value| parse_listener(&value, ADMIN_LISTENER_ENV))
                .transpose()?
                .unwrap_or(admin.listener);
            let mut network = NetworkPolicy::new();
            for host in admin.network.allowed_hosts {
                network = network.allow_host(host);
            }
            for port in admin.network.allowed_ports {
                network = network.allow_port(port);
            }
            for value in admin.network.allowed_networks {
                let network_value = value.parse::<NetworkCidr>().map_err(|error| {
                    invalid(format!("dynamic network `{value}` is invalid: {error}"))
                })?;
                network = network.allow_network(network_value);
            }
            network = network
                .allow_loopback(admin.network.allow_loopback)
                .allow_private(admin.network.allow_private)
                .allow_link_local(admin.network.allow_link_local);
            if let Some(milliseconds) = admin.network.dns_timeout_ms {
                network = network.with_dns_timeout(Duration::from_millis(milliseconds));
            }
            if let Some(maximum) = admin.network.max_resolved_addresses {
                network = network.with_max_resolved_addresses(maximum);
            }
            let mut value = AdminConfig::new(listener, network);
            if let Some(authentication) = admin.authentication {
                value = value.with_authentication_provider(authentication.build(&environment)?);
            }
            if let Some(scope) = admin.status_scope {
                value = value.with_status_scope(scope);
            }
            if let Some(scope) = admin.refresh_scope {
                value = value.with_refresh_scope(scope);
            }
            if let Some(scope) = admin.registration_scope {
                value = value.with_registration_scope(scope);
            }
            if let Some(scope) = admin.removal_scope {
                value = value.with_removal_scope(scope);
            }
            if let Some(scope) = admin.metrics_scope {
                value = value.with_metrics_scope(scope);
            }
            if let Some(bytes) = admin.max_request_body_bytes {
                value = value.with_max_request_body_bytes(bytes);
            }
            value = value
                .allow_unverified_audience_separation(admin.allow_unverified_audience_separation);
            for trusted in admin.trusted_subgraphs {
                let mut binding = TrustedSubgraph::new(
                    trusted.service_subject,
                    trusted.subgraph_id,
                    trusted.name,
                    trusted.metadata_url,
                    trusted.graphql_origin,
                    trusted.schema_origin,
                );
                for (name, value_from_environment) in
                    resolve_headers(trusted.schema_headers_from_env, &environment)?
                {
                    binding = binding.with_schema_header(name, value_from_environment);
                }
                value = value.trust_subgraph(binding);
            }
            config = config.with_admin(value);
        }
        Ok(config)
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FileAuthentication {
    jwks_url: String,
    issuer: String,
    audiences: Vec<String>,
    allowed_algorithms: Option<Vec<String>>,
    cache_ttl_seconds: Option<u64>,
    refresh_interval_seconds: Option<u64>,
    request_timeout_ms: Option<u64>,
    max_jwks_bytes: Option<usize>,
    leeway_seconds: Option<u64>,
    #[serde(default)]
    accept_legacy_scopes: bool,
    #[serde(default)]
    allow_insecure_loopback_jwks: bool,
    #[serde(default)]
    use_environment_proxy: bool,
    unknown_key_refresh_cooldown_seconds: Option<u64>,
    role_scope_catalogue: Option<FileRoleScopeCatalogue>,
}

impl FileAuthentication {
    fn build(
        self,
        environment: &impl Fn(&str) -> Result<Option<String>, RouterError>,
    ) -> Result<Arc<dyn AuthenticationProvider>, RouterError> {
        let authentication = self;
        let mut jwks = JwksAuthenticationConfig::new(
            authentication.jwks_url,
            authentication.issuer,
            authentication.audiences,
        )?;
        if let Some(algorithms) = authentication.allowed_algorithms {
            let mut parsed = Vec::with_capacity(algorithms.len());
            for name in algorithms {
                let algorithm = JwsAlgorithm::from_jws_name(&name).ok_or_else(|| {
                    invalid(format!(
                        "authentication allowedAlgorithms contains unsupported algorithm `{name}`"
                    ))
                })?;
                parsed.push(algorithm);
            }
            jwks = jwks.with_allowed_algorithms(parsed);
        }
        if let Some(seconds) = authentication.cache_ttl_seconds {
            jwks = jwks.with_cache_ttl(Duration::from_secs(seconds));
        }
        if let Some(seconds) = authentication.refresh_interval_seconds {
            jwks = jwks.with_refresh_interval(Duration::from_secs(seconds));
        }
        if let Some(milliseconds) = authentication.request_timeout_ms {
            jwks = jwks.with_request_timeout(Duration::from_millis(milliseconds));
        }
        if let Some(bytes) = authentication.max_jwks_bytes {
            jwks = jwks.with_max_jwks_bytes(bytes);
        }
        if let Some(seconds) = authentication.leeway_seconds {
            jwks = jwks.with_leeway(Duration::from_secs(seconds));
        }
        if let Some(seconds) = authentication.unknown_key_refresh_cooldown_seconds {
            jwks = jwks.with_unknown_key_refresh_cooldown(Duration::from_secs(seconds));
        }
        jwks = jwks.use_environment_proxy(authentication.use_environment_proxy);
        jwks = jwks
            .with_legacy_scope_claims(if authentication.accept_legacy_scopes {
                LegacyScopeClaims::Accept
            } else {
                LegacyScopeClaims::Reject
            })
            .allow_insecure_loopback_http_for_development(
                authentication.allow_insecure_loopback_jwks,
            );
        if let Some(catalogue) = authentication.role_scope_catalogue {
            let catalogue_url = resolve_configured_value(
                catalogue.url,
                catalogue.url_from_env,
                "role-scope catalogue URL",
                environment,
            )?;
            let mut role_scope = RoleScopeCatalogueConfig::new(catalogue_url, catalogue.audience)?;
            if let Some(seconds) = catalogue.cache_ttl_seconds {
                role_scope = role_scope.with_cache_ttl(Duration::from_secs(seconds));
            }
            if let Some(seconds) = catalogue.maximum_staleness_seconds {
                role_scope = role_scope.with_maximum_staleness(Duration::from_secs(seconds));
            }
            if let Some(seconds) = catalogue.maximum_signed_lifetime_seconds {
                role_scope = role_scope.with_maximum_signed_lifetime(Duration::from_secs(seconds));
            }
            if let Some(seconds) = catalogue.clock_skew_leeway_seconds {
                role_scope = role_scope.with_clock_skew_leeway(Duration::from_secs(seconds));
            }
            if catalogue.retry_backoff_seconds.is_some()
                || catalogue.maximum_retry_backoff_seconds.is_some()
            {
                role_scope = role_scope.with_retry_backoff(
                    Duration::from_secs(catalogue.retry_backoff_seconds.unwrap_or(1)),
                    Duration::from_secs(catalogue.maximum_retry_backoff_seconds.unwrap_or(60)),
                );
            }
            if let Some(bytes) = catalogue.max_body_bytes {
                role_scope = role_scope.with_max_body_bytes(bytes);
            }
            for (name, value) in resolve_headers_for(
                catalogue.request_headers_from_env,
                environment,
                "role-scope catalogue request header",
            )? {
                role_scope = role_scope.with_request_header(name, value)?;
            }
            let allow_insecure_loopback_http = resolve_optional_bool(
                catalogue.allow_insecure_loopback_http,
                catalogue.allow_insecure_loopback_http_from_env,
                "role-scope catalogue insecure-loopback policy",
                environment,
            )?;
            role_scope = role_scope
                .allow_insecure_loopback_http_for_development(allow_insecure_loopback_http);
            jwks = jwks.with_role_scope_catalogue(role_scope);
        }
        Ok(Arc::new(JwksAuthenticationProvider::new(jwks)?))
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FileRoleScopeCatalogue {
    url: Option<String>,
    url_from_env: Option<String>,
    audience: String,
    cache_ttl_seconds: Option<u64>,
    maximum_staleness_seconds: Option<u64>,
    maximum_signed_lifetime_seconds: Option<u64>,
    clock_skew_leeway_seconds: Option<u64>,
    retry_backoff_seconds: Option<u64>,
    maximum_retry_backoff_seconds: Option<u64>,
    max_body_bytes: Option<usize>,
    #[serde(default)]
    allow_insecure_loopback_http: bool,
    allow_insecure_loopback_http_from_env: Option<String>,
    #[serde(default)]
    request_headers_from_env: BTreeMap<String, String>,
}

/// File-owned scope policy. Omission and `kind: exact` preserve the router's
/// historical exact-string behavior.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FileScopeMatcher {
    kind: FileScopeMatcherKind,
    separator: Option<char>,
    wildcard: Option<String>,
    wildcard_matches_multi_segment: Option<bool>,
    allow_universal_wildcard: Option<bool>,
    allow_super_scopes_for_exact_only: Option<bool>,
    #[serde(default)]
    super_scopes: Vec<String>,
    #[serde(default)]
    exact_only_scopes: Vec<String>,
    #[serde(default)]
    exact_only_scope_patterns: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
enum FileScopeMatcherKind {
    Exact,
    Hierarchical,
}

impl FileScopeMatcher {
    fn apply(self, config: RouterConfig) -> Result<RouterConfig, RouterError> {
        match self.kind {
            FileScopeMatcherKind::Exact => {
                if self.separator.is_some()
                    || self.wildcard.is_some()
                    || self.wildcard_matches_multi_segment.is_some()
                    || self.allow_universal_wildcard.is_some()
                    || self.allow_super_scopes_for_exact_only.is_some()
                    || !self.super_scopes.is_empty()
                    || !self.exact_only_scopes.is_empty()
                    || !self.exact_only_scope_patterns.is_empty()
                {
                    return Err(invalid(
                        "scopeMatcher kind `exact` does not accept hierarchical options",
                    ));
                }
                Ok(config.with_scope_matcher(Arc::new(ExactScopeMatcher)))
            }
            FileScopeMatcherKind::Hierarchical => build_hierarchical_scope_matcher(
                config,
                self.separator,
                self.wildcard,
                self.wildcard_matches_multi_segment,
                self.allow_universal_wildcard,
                self.allow_super_scopes_for_exact_only,
                self.super_scopes,
                self.exact_only_scopes,
                self.exact_only_scope_patterns,
            ),
        }
    }
}

#[cfg(feature = "auth-agql")]
#[allow(clippy::too_many_arguments)]
fn build_hierarchical_scope_matcher(
    config: RouterConfig,
    separator: Option<char>,
    wildcard: Option<String>,
    wildcard_matches_multi_segment: Option<bool>,
    allow_universal_wildcard: Option<bool>,
    allow_super_scopes_for_exact_only: Option<bool>,
    mut super_scopes: Vec<String>,
    mut exact_only_scopes: Vec<String>,
    mut exact_only_scope_patterns: Vec<String>,
) -> Result<RouterConfig, RouterError> {
    let defaults = HierarchicalScopeOptions::default();
    let separator = separator.unwrap_or(defaults.separator);
    let wildcard = wildcard.unwrap_or(defaults.wildcard);
    validate_scope_syntax(separator, &wildcard)?;
    for (field, scopes) in [
        ("superScopes", super_scopes.as_slice()),
        ("exactOnlyScopes", exact_only_scopes.as_slice()),
        (
            "exactOnlyScopePatterns",
            exact_only_scope_patterns.as_slice(),
        ),
    ] {
        validate_scope_values(field, scopes)?;
    }
    super_scopes.sort();
    super_scopes.dedup();
    exact_only_scopes.sort();
    exact_only_scopes.dedup();
    exact_only_scope_patterns.sort();
    exact_only_scope_patterns.dedup();
    let options = HierarchicalScopeOptions::default()
        .with_separator(separator)
        .with_wildcard(wildcard)
        .with_wildcard_matches_multi_segment(
            wildcard_matches_multi_segment.unwrap_or(defaults.wildcard_matches_multi_segment),
        )
        .with_allow_universal_wildcard(
            allow_universal_wildcard.unwrap_or(defaults.allow_universal_wildcard),
        )
        .with_allow_super_scopes_for_exact_only(
            allow_super_scopes_for_exact_only.unwrap_or(defaults.allow_super_scopes_for_exact_only),
        )
        .with_super_scopes(super_scopes)
        .with_exact_only_scopes(exact_only_scopes)
        .with_exact_only_scope_patterns(exact_only_scope_patterns);
    let matcher = HierarchicalScopeMatch::new(options).map_err(|error| {
        invalid(format!(
            "scopeMatcher hierarchical options are invalid: {error}"
        ))
    })?;
    Ok(config.with_scope_matcher(Arc::new(AgqlScopeMatcher::hierarchical(matcher)?)))
}

#[cfg(not(feature = "auth-agql"))]
#[allow(clippy::too_many_arguments)]
fn build_hierarchical_scope_matcher(
    _config: RouterConfig,
    _separator: Option<char>,
    _wildcard: Option<String>,
    _wildcard_matches_multi_segment: Option<bool>,
    _allow_universal_wildcard: Option<bool>,
    _allow_super_scopes_for_exact_only: Option<bool>,
    _super_scopes: Vec<String>,
    _exact_only_scopes: Vec<String>,
    _exact_only_scope_patterns: Vec<String>,
) -> Result<RouterConfig, RouterError> {
    Err(invalid(
        "scopeMatcher kind `hierarchical` requires the `auth-agql` feature",
    ))
}

#[cfg(feature = "auth-agql")]
fn validate_scope_syntax(separator: char, wildcard: &str) -> Result<(), RouterError> {
    if separator.is_whitespace() || separator.is_control() {
        return Err(invalid("scopeMatcher separator must be visible"));
    }
    // Scope-template values are limited to letters, digits, `-` and `_`. The
    // separator and wildcard must stay outside that set, so no substituted
    // value can introduce either one.
    crate::agql::validate_hierarchical_syntax(separator, wildcard)?;
    if wildcard.is_empty()
        || wildcard
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(invalid(
            "scopeMatcher wildcard must be a non-empty segment without whitespace",
        ));
    }
    Ok(())
}

#[cfg(feature = "auth-agql")]
fn validate_scope_values(field: &str, scopes: &[String]) -> Result<(), RouterError> {
    if scopes.iter().any(|scope| {
        scope.is_empty()
            || scope
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
    }) {
        return Err(invalid(format!(
            "scopeMatcher {field} contains an empty scope or whitespace"
        )));
    }
    Ok(())
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FileSubgraph {
    name: String,
    graphql_url: String,
    sdl_url: String,
    protocol_url: Option<String>,
    subscription_websocket_path: Option<String>,
    #[serde(default)]
    schema_headers_from_env: BTreeMap<String, String>,
}

/// Opt-in router-hosted `node(NodeId)` lookup.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FileByteRoute {
    prefix: String,
    upstream: String,
    #[serde(default)]
    public: bool,
    #[serde(default)]
    allow_range: bool,
    #[serde(default)]
    allow_set_cookie: bool,
    #[serde(default)]
    forward_request_headers: Vec<String>,
    #[serde(default)]
    pass_response_headers: Vec<String>,
    max_response_bytes: Option<u64>,
    max_concurrent_requests: Option<usize>,
    max_requests_per_second: Option<usize>,
    connect_timeout_ms: Option<u64>,
    idle_timeout_ms: Option<u64>,
    max_duration_ms: Option<u64>,
}

impl FileByteRoute {
    fn build(self) -> ByteRoute {
        let mut route = ByteRoute::new(self.prefix, self.upstream)
            .public(self.public)
            .allow_range(self.allow_range)
            .allow_set_cookie(self.allow_set_cookie);
        for name in self.forward_request_headers {
            route = route.forward_request_header(name);
        }
        for name in self.pass_response_headers {
            route = route.pass_response_header(name);
        }
        if let Some(bytes) = self.max_response_bytes {
            route = route.with_max_response_bytes(bytes);
        }
        if let Some(maximum) = self.max_concurrent_requests {
            route = route.with_max_concurrent_requests(maximum);
        }
        if let Some(maximum) = self.max_requests_per_second {
            route = route.with_max_requests_per_second(maximum);
        }
        if let Some(milliseconds) = self.connect_timeout_ms {
            route = route.with_connect_timeout(Duration::from_millis(milliseconds));
        }
        if let Some(milliseconds) = self.idle_timeout_ms {
            route = route.with_idle_timeout(Duration::from_millis(milliseconds));
        }
        if let Some(milliseconds) = self.max_duration_ms {
            route = route.with_max_duration(Duration::from_millis(milliseconds));
        }
        route
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FileNodeLookup {
    max_nodes: Option<usize>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FileRequestLimits {
    max_request_body_bytes: Option<usize>,
    max_request_header_bytes: Option<usize>,
    max_parser_tokens: Option<usize>,
    max_depth: Option<usize>,
    max_aliases: Option<usize>,
    max_directives: Option<usize>,
    max_fields: Option<usize>,
}

impl FileRequestLimits {
    fn build(self) -> RequestLimits {
        let mut value = RequestLimits::new();
        if let Some(limit) = self.max_request_body_bytes {
            value = value.with_max_request_body_bytes(limit);
        }
        if let Some(limit) = self.max_request_header_bytes {
            value = value.with_max_request_header_bytes(limit);
        }
        if let Some(limit) = self.max_parser_tokens {
            value = value.with_max_parser_tokens(limit);
        }
        if let Some(limit) = self.max_depth {
            value = value.with_max_depth(limit);
        }
        if let Some(limit) = self.max_aliases {
            value = value.with_max_aliases(limit);
        }
        if let Some(limit) = self.max_directives {
            value = value.with_max_directives(limit);
        }
        if let Some(limit) = self.max_fields {
            value = value.with_max_fields(limit);
        }
        value
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FileSubscriptions {
    max_connections: Option<usize>,
    max_pending_connections: Option<usize>,
    max_connection_attempts_per_second: Option<usize>,
    max_operations_per_connection: Option<usize>,
    broadcast_capacity: Option<usize>,
    subgraph_buffer_capacity: Option<usize>,
    max_client_message_bytes: Option<usize>,
    max_result_bytes: Option<usize>,
    connection_init_timeout_ms: Option<u64>,
    idle_timeout_ms: Option<u64>,
    ping_interval_ms: Option<u64>,
}

impl FileSubscriptions {
    fn build(self) -> Result<SubscriptionConfig, RouterError> {
        let mut value = SubscriptionConfig::new();
        if let Some(limit) = self.max_connections {
            value = value.with_max_connections(limit);
        }
        if let Some(limit) = self.max_pending_connections {
            value = value.with_max_pending_connections(limit);
        }
        if let Some(limit) = self.max_connection_attempts_per_second {
            value = value.with_max_connection_attempts_per_second(limit);
        }
        if let Some(limit) = self.max_operations_per_connection {
            value = value.with_max_operations_per_connection(limit);
        }
        if let Some(limit) = self.broadcast_capacity {
            value = value.with_broadcast_capacity(limit);
        }
        if let Some(limit) = self.subgraph_buffer_capacity {
            value = value.with_subgraph_buffer_capacity(limit);
        }
        if let Some(limit) = self.max_client_message_bytes {
            value = value.with_max_client_message_bytes(limit);
        }
        if let Some(limit) = self.max_result_bytes {
            value = value.with_max_result_bytes(limit);
        }
        if let Some(milliseconds) = self.connection_init_timeout_ms {
            value = value.with_connection_init_timeout(Duration::from_millis(milliseconds));
        }
        if let Some(milliseconds) = self.idle_timeout_ms {
            value = value.with_idle_timeout(Duration::from_millis(milliseconds));
        }
        if let Some(milliseconds) = self.ping_interval_ms {
            value = value.with_ping_interval(Duration::from_millis(milliseconds));
        }
        value.validate()?;
        Ok(value)
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FileAdmin {
    listener: SocketAddr,
    authentication: Option<FileAuthentication>,
    network: FileNetworkPolicy,
    #[serde(default)]
    trusted_subgraphs: Vec<FileTrustedSubgraph>,
    status_scope: Option<String>,
    refresh_scope: Option<String>,
    registration_scope: Option<String>,
    removal_scope: Option<String>,
    metrics_scope: Option<String>,
    max_request_body_bytes: Option<usize>,
    #[serde(default)]
    allow_unverified_audience_separation: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FileNetworkPolicy {
    #[serde(default)]
    allowed_hosts: Vec<String>,
    #[serde(default)]
    allowed_ports: Vec<u16>,
    #[serde(default)]
    allowed_networks: Vec<String>,
    #[serde(default)]
    allow_loopback: bool,
    #[serde(default)]
    allow_private: bool,
    #[serde(default)]
    allow_link_local: bool,
    dns_timeout_ms: Option<u64>,
    max_resolved_addresses: Option<usize>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FileTrustedSubgraph {
    service_subject: String,
    subgraph_id: String,
    name: String,
    metadata_url: String,
    graphql_origin: String,
    schema_origin: String,
    #[serde(default)]
    schema_headers_from_env: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FileTelemetry {
    log_level: Option<FileLogLevel>,
    #[serde(default)]
    text_logs_for_development: bool,
    prometheus: Option<FilePrometheus>,
}

impl FileTelemetry {
    fn build(self) -> RouterTelemetryConfig {
        let mut value = RouterTelemetryConfig::new()
            .with_text_logs_for_development(self.text_logs_for_development);
        if let Some(level) = self.log_level {
            value = value.with_log_level(level.into());
        }
        if let Some(prometheus) = self.prometheus {
            value = value.omit_operation_name_from_metrics(prometheus.omit_operation_name);
            value = match prometheus.host {
                Some(host) => value.with_prometheus_listener(
                    std::net::SocketAddr::new(host, prometheus.port),
                    prometheus.path,
                ),
                None => value.with_prometheus(prometheus.port, prometheus.path),
            };
        }
        value
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum FileLogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

impl From<FileLogLevel> for RouterLogLevel {
    fn from(value: FileLogLevel) -> Self {
        match value {
            FileLogLevel::Debug => Self::Debug,
            FileLogLevel::Info => Self::Info,
            FileLogLevel::Warn => Self::Warn,
            FileLogLevel::Error => Self::Error,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FilePrometheus {
    /// Optional IP address literal for the scrape listener. Omitted, the
    /// exporter binds the public listener's IP address.
    host: Option<std::net::IpAddr>,
    port: u16,
    /// Removes the client-chosen operation-name attribute from metrics.
    #[serde(default)]
    omit_operation_name: bool,
    #[serde(default = "default_metrics_path")]
    path: String,
}

fn resolve_headers(
    headers: BTreeMap<String, String>,
    environment: &impl Fn(&str) -> Result<Option<String>, RouterError>,
) -> Result<BTreeMap<String, String>, RouterError> {
    resolve_headers_for(headers, environment, "schema header")
}

fn resolve_headers_for(
    headers: BTreeMap<String, String>,
    environment: &impl Fn(&str) -> Result<Option<String>, RouterError>,
    resource: &'static str,
) -> Result<BTreeMap<String, String>, RouterError> {
    headers
        .into_iter()
        .map(|(name, variable)| {
            let value = environment(&variable)?.ok_or_else(|| {
                invalid(format!(
                    "required {resource} environment variable `{variable}` is missing"
                ))
            })?;
            if value.is_empty() {
                return Err(invalid(format!(
                    "required {resource} environment variable `{variable}` is empty"
                )));
            }
            Ok((name, value))
        })
        .collect()
}

fn resolve_configured_value(
    literal: Option<String>,
    from_environment: Option<String>,
    resource: &'static str,
    environment: &impl Fn(&str) -> Result<Option<String>, RouterError>,
) -> Result<String, RouterError> {
    match (literal, from_environment) {
        (Some(value), None) if !value.is_empty() => Ok(value),
        (None, Some(variable)) => environment(&variable)?
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                invalid(format!(
                    "required {resource} environment variable `{variable}` is missing or empty"
                ))
            }),
        (Some(_), Some(_)) => Err(invalid(format!(
            "{resource} must select exactly one of a literal value or an environment variable"
        ))),
        _ => Err(invalid(format!("{resource} is required"))),
    }
}

fn resolve_optional_bool(
    literal: bool,
    from_environment: Option<String>,
    resource: &'static str,
    environment: &impl Fn(&str) -> Result<Option<String>, RouterError>,
) -> Result<bool, RouterError> {
    let Some(variable) = from_environment else {
        return Ok(literal);
    };
    if literal {
        return Err(invalid(format!(
            "{resource} must select either the literal flag or an environment variable"
        )));
    }
    match environment(&variable)?.as_deref() {
        Some("1" | "true" | "TRUE") => Ok(true),
        Some("0" | "false" | "FALSE") => Ok(false),
        Some(_) => Err(invalid(format!(
            "{resource} environment variable `{variable}` must be true or false"
        ))),
        None => Ok(false),
    }
}

fn read_environment(name: &str) -> Result<Option<String>, RouterError> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err(invalid(format!(
            "environment variable `{name}` is not valid UTF-8"
        ))),
    }
}

fn parse_listener(value: &str, name: &str) -> Result<SocketAddr, RouterError> {
    value
        .parse()
        .map_err(|_| invalid(format!("environment listener override `{name}` is invalid")))
}

fn default_graphql_path() -> String {
    "/graphql".to_owned()
}

fn default_metrics_path() -> String {
    "/metrics".to_owned()
}

fn invalid(message: impl Into<String>) -> RouterError {
    RouterError::new(RouterErrorKind::InvalidConfiguration, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r#"{
        "listener": "127.0.0.1:4000",
        "authentication": {
            "jwksUrl": "https://identity.example/jwks.json",
            "issuer": "https://identity.example",
            "audiences": ["router"]
        },
        "subgraphs": [{
            "name": "products",
            "graphqlUrl": "http://127.0.0.1:4100/graphql",
            "sdlUrl": "http://127.0.0.1:4100/sdl",
            "protocolUrl": "http://127.0.0.1:4100/.well-known/graphql-router",
            "schemaHeadersFromEnv": {"authorization": "PRODUCTS_SCHEMA_TOKEN"}
        }],
        "publicRequestTimeoutMs": 45000,
        "subgraphRequestTimeoutMs": 5000,
        "maxSubgraphConnectionsPerHost": 75,
        "nodeLookup": {"maxNodes": 50},
        "requestLimits": {"maxDepth": 12},
        "introspection": true,
        "refusalOutcome": true,
        "subscriptions": {"maxConnectionAttemptsPerSecond": 55, "maxPendingConnections": 7},
        "telemetry": {"logLevel": "warn", "prometheus": {"port": 4900}}
    }"#;

    #[test]
    fn admin_authentication_and_outbound_transport_settings_are_loaded() {
        let file = |admin_audience: &str, admin_extra: &str| {
            RouterFileConfig::from_json(&format!(
                r#"{{
                    "listener": "127.0.0.1:4000",
                    "allowPlaintextHttp": true,
                    "useEnvironmentProxy": true,
                    "authentication": {{
                        "jwksUrl": "https://identity.example/jwks.json",
                        "issuer": "https://identity.example",
                        "audiences": ["router"],
                        "useEnvironmentProxy": true,
                        "unknownKeyRefreshCooldownSeconds": 60
                    }},
                    "subgraphs": [{{
                        "name": "products",
                        "graphqlUrl": "http://products.internal/graphql",
                        "sdlUrl": "http://products.internal/sdl",
                        "protocolUrl": "http://products.internal/.well-known/graphql-router"
                    }}],
                    "admin": {{
                        "listener": "127.0.0.1:4001",
                        "authentication": {{
                            "jwksUrl": "https://identity.example/jwks.json",
                            "issuer": "https://identity.example",
                            "audiences": ["{admin_audience}"]
                        }},
                        "network": {{}}{admin_extra}
                    }}
                }}"#
            ))
            .unwrap()
            .into_router_config_with(|_| Ok(None))
            .unwrap()
        };
        let config = file("router-admin", "").validate().unwrap();
        assert!(
            !config
                .admin
                .as_ref()
                .unwrap()
                .allow_unverified_audience_separation
        );
        assert!(config.allow_plaintext_http);
        assert!(config.use_environment_proxy);
        assert_eq!(
            config
                .admin
                .as_ref()
                .and_then(|admin| admin.authentication.as_ref())
                .and_then(|provider| provider.accepted_audiences()),
            Some(&["router-admin".to_owned()][..])
        );
        let error = file("router", "").validate().unwrap_err();
        assert!(
            error.to_string().contains("public token audience"),
            "{error}"
        );
        let opt_out = r#", "allowUnverifiedAudienceSeparation": true"#;
        let config = file("router-admin", opt_out).validate().unwrap();
        assert!(
            config
                .admin
                .as_ref()
                .unwrap()
                .allow_unverified_audience_separation
        );
        // The opt-out never permits overlapping reported audiences.
        let error = file("router", opt_out).validate().unwrap_err();
        assert!(
            error.to_string().contains("public token audience"),
            "{error}"
        );
    }

    #[test]
    fn prometheus_scrape_address_is_opt_in_and_otherwise_follows_the_public_listener() {
        let telemetry =
            |prometheus: &str| {
                let file = FILE.replace(r#""prometheus": {"port": 4900}"#, prometheus);
                RouterFileConfig::from_json(&file)
                    .unwrap()
                    .into_router_config_with(|name| {
                        Ok((name == "PRODUCTS_SCHEMA_TOKEN")
                            .then(|| "Bearer schema-secret".to_owned()))
                    })
                    .unwrap()
                    .validate()
                    .map(|config| config.telemetry.prometheus_listener(config.listener))
            };
        assert_eq!(
            telemetry(r#""prometheus": {"port": 4900}"#).unwrap(),
            Some("127.0.0.1:4900".parse().unwrap()),
            "without a host the exporter keeps the public listener's IP address"
        );
        assert_eq!(
            telemetry(r#""prometheus": {"host": "127.0.0.2", "port": 4900, "path": "/internal"}"#)
                .unwrap(),
            Some("127.0.0.2:4900".parse().unwrap())
        );
        assert_eq!(
            telemetry(r#""prometheus": {"host": "::1", "port": 4900}"#).unwrap(),
            Some("[::1]:4900".parse().unwrap())
        );
        // The port must still differ from the public port on another address.
        let error = telemetry(r#""prometheus": {"host": "127.0.0.2", "port": 4000}"#).unwrap_err();
        assert!(error.to_string().contains("distinct"), "{error}");
        // Host names would need DNS at startup, and an IPv6 zone ID names a
        // host-local interface; only plain IP literals are accepted.
        for host in ["metrics.internal", "fe80::1%2", "fe80::1%eth0", "[::1]"] {
            assert!(
                RouterFileConfig::from_json(&FILE.replace(
                    r#""prometheus": {"port": 4900}"#,
                    &format!(r#""prometheus": {{"host": "{host}", "port": 4900}}"#)
                ))
                .is_err(),
                "{host}"
            );
        }
        let omit = |prometheus: &str| {
            RouterFileConfig::from_json(
                &FILE.replace(r#""prometheus": {"port": 4900}"#, prometheus),
            )
            .unwrap()
            .into_router_config_with(|name| {
                Ok((name == "PRODUCTS_SCHEMA_TOKEN").then(|| "Bearer schema-secret".to_owned()))
            })
            .unwrap()
            .telemetry
            .omit_operation_name_from_metrics
        };
        assert!(!omit(r#""prometheus": {"port": 4900}"#), "off by default");
        assert!(omit(
            r#""prometheus": {"port": 4900, "omitOperationName": true}"#
        ));
    }

    #[test]
    fn strict_file_configuration_resolves_only_named_environment_values() {
        let file = RouterFileConfig::from_json(FILE).unwrap();
        let debug = format!("{file:?}");
        assert!(!debug.contains("schema-secret"));
        let config = file
            .into_router_config_with(|name| {
                Ok(match name {
                    "PRODUCTS_SCHEMA_TOKEN" => Some("Bearer schema-secret".to_owned()),
                    PUBLIC_LISTENER_ENV => Some("127.0.0.1:4200".to_owned()),
                    _ => None,
                })
            })
            .unwrap();
        assert_eq!(config.listener, "127.0.0.1:4200".parse().unwrap());
        assert_eq!(config.request_limits.max_depth, 12);
        assert_eq!(config.public_request_timeout, Duration::from_secs(45));
        assert_eq!(config.subgraph_request_timeout, Duration::from_secs(5));
        assert_eq!(config.max_subgraph_connections_per_host, 75);
        assert_eq!(
            config.node_lookup,
            Some(NodeLookupConfig::new().with_max_nodes(50))
        );
        assert_eq!(
            config
                .subscriptions
                .as_ref()
                .unwrap()
                .max_connection_attempts_per_second,
            55
        );
        assert_eq!(
            config
                .subscriptions
                .as_ref()
                .unwrap()
                .pending_connection_limit(),
            7
        );
        assert_eq!(
            config.subscriptions.as_ref().unwrap().max_result_bytes(),
            1024 * 1024,
            "file configuration defaults subscriptions.maxResultBytes to 1 MiB"
        );
        let configured_result = RouterFileConfig::from_json(&FILE.replace(
            "\"maxPendingConnections\": 7",
            "\"maxPendingConnections\": 7, \"maxResultBytes\": 2097152",
        ))
        .unwrap()
        .into_router_config_with(|name| {
            Ok((name == "PRODUCTS_SCHEMA_TOKEN").then(|| "Bearer schema-secret".to_owned()))
        })
        .unwrap();
        assert_eq!(
            configured_result
                .subscriptions
                .as_ref()
                .unwrap()
                .max_result_bytes(),
            2 * 1024 * 1024
        );
        for invalid in [0_usize, 65_535, 16_777_217] {
            let invalid_json = FILE.replace(
                "\"maxPendingConnections\": 7",
                &format!("\"maxPendingConnections\": 7, \"maxResultBytes\": {invalid}"),
            );
            let err =
                RouterFileConfig::from_json(&invalid_json)
                    .unwrap()
                    .into_router_config_with(|name| {
                        Ok((name == "PRODUCTS_SCHEMA_TOKEN")
                            .then(|| "Bearer schema-secret".to_owned()))
                    })
                    .expect_err("out-of-range subscriptions.maxResultBytes must fail config load");
            assert_eq!(err.kind(), RouterErrorKind::InvalidConfiguration);
            assert!(
                err.to_string().contains("maximum WebSocket result size"),
                "unexpected error for {invalid}: {err}"
            );
        }
        assert!(config.introspection);
        assert!(
            !RouterFileConfig::from_json(&FILE.replace("\"introspection\": true,", ""))
                .unwrap()
                .into_router_config_with(|name| Ok(
                    (name == "PRODUCTS_SCHEMA_TOKEN").then(|| "Bearer schema-secret".to_owned())
                ))
                .unwrap()
                .introspection,
            "file configuration keeps introspection off unless it is named"
        );
        assert!(config.refusal_outcome);
        assert!(
            !RouterFileConfig::from_json(&FILE.replace("\"refusalOutcome\": true,", ""))
                .unwrap()
                .into_router_config_with(|name| Ok(
                    (name == "PRODUCTS_SCHEMA_TOKEN").then(|| "Bearer schema-secret".to_owned())
                ))
                .unwrap()
                .refusal_outcome,
            "file configuration keeps the refusal outcome off unless it is named"
        );
        assert_eq!(config.telemetry.prometheus_port, Some(4900));
        assert_eq!(
            config.subgraphs[0].schema_headers["authorization"],
            "Bearer schema-secret"
        );
        assert!(
            config
                .scope_matcher
                .matches("products.read", "products.read")
        );
        assert!(!config.scope_matcher.matches("products.*", "products.read"));
        assert!(!format!("{config:?}").contains("schema-secret"));
    }

    #[test]
    fn subgraph_error_allowlist_requires_the_allowlist_mode() {
        let parse = |fields: &str| {
            RouterFileConfig::from_json(&format!(
                r#"{{"listener":"127.0.0.1:1","anonymousDevelopment":true,"subgraphs":[{{"name":"products","graphqlUrl":"https://products.example/graphql","sdlUrl":"https://products.example/sdl"}}],{fields}}}"#
            ))
            .unwrap()
            .into_router_config_with(|_| Ok(None))
            .and_then(RouterConfig::validate)
        };
        for mode in ["none", "all"] {
            let error = parse(&format!(
                r#""maskSubgraphErrors":"{mode}","subgraphErrorCodeAllowlist":["INVALID_INPUT"]"#
            ))
            .unwrap_err();
            assert!(error.to_string().contains("allowlist-by-code"), "{error}");
        }
        let error = parse(r#""subgraphErrorCodeAllowlist":["INVALID_INPUT"]"#).unwrap_err();
        assert!(error.to_string().contains("allowlist-by-code"), "{error}");
        let error = parse(r#""maskSubgraphErrors":"allowlist-by-code""#).unwrap_err();
        assert!(error.to_string().contains("at least one code"), "{error}");
        let error =
            parse(r#""maskSubgraphErrors":"allowlist-by-code","subgraphErrorCodeAllowlist":[]"#)
                .unwrap_err();
        assert!(error.to_string().contains("at least one code"), "{error}");
        let config = parse(
            r#""maskSubgraphErrors":"allowlist-by-code","subgraphErrorCodeAllowlist":["INVALID_INPUT"]"#,
        )
        .unwrap();
        assert_eq!(
            config.subgraph_error_masking,
            SubgraphErrorMasking::AllowlistByCode {
                codes: BTreeSet::from(["INVALID_INPUT".to_owned()])
            }
        );
        for fields in [
            r#""maskSubgraphErrors":"all""#,
            r#""maskSubgraphErrors":"all","subgraphErrorCodeAllowlist":[]"#,
        ] {
            assert_eq!(
                parse(fields).unwrap().subgraph_error_masking,
                SubgraphErrorMasking::All
            );
        }
        assert_eq!(
            parse(r#""maskSubgraphErrors":"none""#)
                .unwrap()
                .subgraph_error_masking,
            SubgraphErrorMasking::None
        );
    }

    #[test]
    fn file_configuration_rejects_unknown_fields_and_missing_secrets() {
        assert!(RouterFileConfig::from_json(r#"{"listener":"127.0.0.1:1","oops":1}"#).is_err());
        assert!(
            RouterFileConfig::from_json(FILE)
                .unwrap()
                .into_router_config_with(|_| Ok(None))
                .is_err()
        );
    }

    #[test]
    fn persisted_documents_file_option_is_local_only() {
        let json = FILE.replacen("\"publicRequestTimeoutMs\"", r#""persistedDocuments": {"path": "/tmp/operations.json", "strict": true}, "publicRequestTimeoutMs""#, 1);
        assert!(RouterFileConfig::from_json(&json).is_ok());
        assert!(RouterFileConfig::from_json(&json.replace(r#", "strict": true"#, "")).is_err());
        for storage in ["hive", "s3", "storage"] {
            let remote = json.replace(
                r#""path": "/tmp/operations.json""#,
                &format!(r#""storage": {{"type": "{storage}"}}"#),
            );
            assert!(RouterFileConfig::from_json(&remote).is_err());
        }
    }

    #[test]
    fn byte_routes_are_off_by_default_and_strictly_parsed() {
        let environment = |name: &str| {
            Ok((name == "PRODUCTS_SCHEMA_TOKEN").then(|| "Bearer schema-secret".to_owned()))
        };
        let config = RouterFileConfig::from_json(FILE)
            .unwrap()
            .into_router_config_with(environment)
            .unwrap();
        assert!(config.byte_routes.is_empty());

        let json = FILE.replacen(
            "\"publicRequestTimeoutMs\"",
            r#""byteRoutes": [
                {"prefix": "/files", "upstream": "http://127.0.0.1:4100/downloads"},
                {
                    "prefix": "/shared",
                    "upstream": "http://127.0.0.1:4100/shared",
                    "public": true,
                    "allowRange": true,
                    "allowSetCookie": true,
                    "forwardRequestHeaders": ["x-request-id"],
                    "passResponseHeaders": ["x-checksum"],
                    "maxResponseBytes": 1024,
                    "maxConcurrentRequests": 2,
                    "maxRequestsPerSecond": 3,
                    "connectTimeoutMs": 400,
                    "idleTimeoutMs": 500,
                    "maxDurationMs": 600
                }
            ],
            "publicRequestTimeoutMs""#,
            1,
        );
        let config = RouterFileConfig::from_json(&json)
            .unwrap()
            .into_router_config_with(environment)
            .unwrap()
            .validate()
            .unwrap();
        let [files, shared] = config.byte_routes.as_slice() else {
            panic!("two byte routes");
        };
        assert!(!files.public && !files.allow_range && !files.allow_set_cookie);
        assert_eq!(files.max_response_bytes, 64 * 1024 * 1024);
        assert!(shared.public && shared.allow_range && shared.allow_set_cookie);
        assert!(shared.forward_request_headers.contains("x-request-id"));
        assert!(shared.pass_response_headers.contains("x-checksum"));
        assert_eq!(shared.max_response_bytes, 1024);
        assert_eq!(shared.max_concurrent_requests, 2);
        assert_eq!(shared.max_requests_per_second, 3);
        assert_eq!(shared.connect_timeout, Duration::from_millis(400));
        assert_eq!(shared.idle_timeout, Duration::from_millis(500));
        assert_eq!(shared.max_duration, Duration::from_millis(600));

        let unknown = json.replacen("\"public\": true", "\"public\": true, \"hosts\": []", 1);
        assert!(RouterFileConfig::from_json(&unknown).is_err());
        let traversal = json.replacen("\"/files\"", "\"/files/..\"", 1);
        assert!(
            RouterFileConfig::from_json(&traversal)
                .unwrap()
                .into_router_config_with(environment)
                .unwrap()
                .validate()
                .is_err()
        );
    }

    #[cfg(feature = "auth-agql")]
    #[test]
    fn hierarchical_file_matcher_preserves_default_and_flips_only_configured_super_scopes() {
        let json = FILE.replacen(
            "\"authentication\":",
            r#""scopeMatcher": {
                "kind": "hierarchical",
                "allowUniversalWildcard": true,
                "superScopes": ["root.admin", "operations.breakglass"],
                "exactOnlyScopes": ["payments.credentials.release"],
                "exactOnlyScopePatterns": ["payments.account.*.credentials.release"]
            },
            "authentication":"#,
            1,
        );
        let compatibility_default = RouterFileConfig::from_json(&json)
            .unwrap()
            .into_router_config_with(|name| {
                Ok((name == "PRODUCTS_SCHEMA_TOKEN").then(|| "Bearer secret".to_owned()))
            })
            .unwrap();
        let enabled_json = json.replacen(
            r#""kind": "hierarchical","#,
            r#""kind": "hierarchical",
                "allowSuperScopesForExactOnly": true,"#,
            1,
        );
        let enabled = RouterFileConfig::from_json(&enabled_json)
            .unwrap()
            .into_router_config_with(|name| {
                Ok((name == "PRODUCTS_SCHEMA_TOKEN").then(|| "Bearer secret".to_owned()))
            })
            .unwrap();

        for (granted, required, expected) in [
            ("orders.read", "orders.read", true),
            ("orders.*", "orders.read", true),
            ("orders.*", "orders.items.read", true),
            ("orders.*.read", "orders.items.read", true),
            ("*", "orders.delete", true),
            ("root.admin", "orders.delete", true),
            ("operations.breakglass", "orders.delete", true),
            ("root.admin.copy", "orders.delete", false),
            ("unrelated.scope", "orders.delete", false),
        ] {
            assert_eq!(
                compatibility_default
                    .scope_matcher
                    .matches(granted, required),
                expected,
                "default ordinary grant {granted:?} for requirement {required:?}"
            );
            assert_eq!(
                enabled.scope_matcher.matches(granted, required),
                expected,
                "enabled ordinary grant {granted:?} for requirement {required:?}"
            );
        }

        for (granted, required, default_expected, enabled_expected) in [
            (
                "payments.credentials.release",
                "payments.credentials.release",
                true,
                true,
            ),
            ("payments.*", "payments.credentials.release", false, false),
            (
                "payments.*.release",
                "payments.credentials.release",
                false,
                false,
            ),
            ("*", "payments.credentials.release", false, false),
            ("root.admin", "payments.credentials.release", false, true),
            (
                "operations.breakglass",
                "payments.credentials.release",
                false,
                true,
            ),
            (
                "root.admin.copy",
                "payments.credentials.release",
                false,
                false,
            ),
            (
                "unrelated.scope",
                "payments.credentials.release",
                false,
                false,
            ),
            (
                "root.admin",
                "payments.account.7.credentials.release",
                false,
                true,
            ),
            (
                "payments.account.*",
                "payments.account.7.credentials.release",
                false,
                false,
            ),
            (
                "payments.account.7.credentials.release",
                "payments.account.7.credentials.release",
                true,
                true,
            ),
        ] {
            assert_eq!(
                compatibility_default
                    .scope_matcher
                    .matches(granted, required),
                default_expected,
                "default exact-only grant {granted:?} for requirement {required:?}"
            );
            assert_eq!(
                enabled.scope_matcher.matches(granted, required),
                enabled_expected,
                "enabled exact-only grant {granted:?} for requirement {required:?}"
            );
        }
    }

    #[cfg(feature = "auth-agql")]
    #[test]
    fn hierarchical_file_matcher_syntax_stays_outside_template_values() {
        for options in [
            r#""separator": "-""#,
            r#""separator": "a""#,
            r#""wildcard": "any""#,
            r#""wildcard": "_""#,
        ] {
            let json = FILE.replacen(
                "\"authentication\":",
                &format!(
                    r#""scopeMatcher": {{"kind": "hierarchical", {options}}},
            "authentication":"#
                ),
                1,
            );
            let error = RouterFileConfig::from_json(&json)
                .unwrap()
                .into_router_config_with(|name| {
                    Ok((name == "PRODUCTS_SCHEMA_TOKEN").then(|| "Bearer secret".to_owned()))
                })
                .unwrap_err();
            assert_eq!(
                error.kind(),
                RouterErrorKind::InvalidConfiguration,
                "{options}"
            );
        }
    }

    #[test]
    fn exact_only_super_scope_file_option_is_strictly_parsed() {
        let malformed = FILE.replacen(
            "\"authentication\":",
            r#""scopeMatcher": {
                "kind": "hierarchical",
                "allowSuperScopesForExactOnly": "yes"
            },
            "authentication":"#,
            1,
        );
        assert!(RouterFileConfig::from_json(&malformed).is_err());

        let unknown = malformed.replace(
            r#""allowSuperScopesForExactOnly": "yes""#,
            r#""exactOnlySuperScopes": true"#,
        );
        assert!(RouterFileConfig::from_json(&unknown).is_err());
    }

    #[cfg(not(feature = "auth-agql"))]
    #[test]
    fn hierarchical_file_matcher_requires_auth_agql_feature() {
        let json = FILE.replacen(
            "\"authentication\":",
            r#""scopeMatcher": {"kind": "hierarchical"},
            "authentication":"#,
            1,
        );
        let error = RouterFileConfig::from_json(&json)
            .unwrap()
            .into_router_config_with(|name| {
                Ok((name == "PRODUCTS_SCHEMA_TOKEN").then(|| "Bearer secret".to_owned()))
            })
            .unwrap_err();
        assert!(error.to_string().contains("auth-agql"));
    }

    #[test]
    fn exact_file_matcher_rejects_hierarchical_options() {
        let json = FILE.replacen(
            "\"authentication\":",
            r#""scopeMatcher": {"kind": "exact", "allowSuperScopesForExactOnly": false},
            "authentication":"#,
            1,
        );
        let error = RouterFileConfig::from_json(&json)
            .unwrap()
            .into_router_config_with(|name| {
                Ok((name == "PRODUCTS_SCHEMA_TOKEN").then(|| "Bearer secret".to_owned()))
            })
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("kind `exact` does not accept hierarchical options")
        );
    }

    #[cfg(feature = "auth-agql")]
    #[test]
    fn signed_role_scope_catalogue_file_configuration_is_strict_and_opt_in() {
        let json = FILE.replacen(
            r#""audiences": ["router"]"#,
            r#""audiences": ["router"],
            "refreshIntervalSeconds": 30,
            "roleScopeCatalogue": {
                "urlFromEnv": "ROLE_SCOPE_URL",
                "audience": "resource-servers",
                "cacheTtlSeconds": 120,
                "maximumStalenessSeconds": 600,
                "maximumSignedLifetimeSeconds": 86400,
                "clockSkewLeewaySeconds": 30,
                "retryBackoffSeconds": 2,
                "maximumRetryBackoffSeconds": 30,
                "maxBodyBytes": 262144,
                "requestHeadersFromEnv": {"authorization": "ROLE_SCOPE_TOKEN"}
            }"#,
            1,
        );
        RouterFileConfig::from_json(&json)
            .unwrap()
            .into_router_config_with(|name| {
                Ok(match name {
                    "PRODUCTS_SCHEMA_TOKEN" => Some("Bearer schema-secret".to_owned()),
                    "ROLE_SCOPE_URL" => Some("https://identity.example/role-scopes".to_owned()),
                    "ROLE_SCOPE_TOKEN" => Some("Bearer catalogue-secret".to_owned()),
                    _ => None,
                })
            })
            .unwrap();

        let missing = RouterFileConfig::from_json(&json)
            .unwrap()
            .into_router_config_with(|name| {
                Ok((name == "PRODUCTS_SCHEMA_TOKEN").then(|| "Bearer schema-secret".to_owned()))
            })
            .unwrap_err();
        assert!(missing.to_string().contains("ROLE_SCOPE_URL"));

        let config = RouterFileConfig::from_json(&json)
            .unwrap()
            .into_router_config_with(|name| {
                Ok(match name {
                    "PRODUCTS_SCHEMA_TOKEN" => Some("Bearer schema-secret".to_owned()),
                    "ROLE_SCOPE_URL" => Some("https://identity.example/role-scopes".to_owned()),
                    "ROLE_SCOPE_TOKEN" => Some("Bearer catalogue-secret".to_owned()),
                    _ => None,
                })
            })
            .unwrap();
        let provider = format!("{:?}", config.authentication.as_ref().unwrap());
        assert!(provider.contains("maximum_staleness: 600s"), "{provider}");
        let unbounded = RouterFileConfig::from_json(&json.replacen(
            r#""maximumStalenessSeconds": 600"#,
            r#""maximumStalenessSeconds": 86401"#,
            1,
        ))
        .unwrap()
        .into_router_config_with(|name| {
            Ok(match name {
                "PRODUCTS_SCHEMA_TOKEN" => Some("Bearer schema-secret".to_owned()),
                "ROLE_SCOPE_URL" => Some("https://identity.example/role-scopes".to_owned()),
                "ROLE_SCOPE_TOKEN" => Some("Bearer catalogue-secret".to_owned()),
                _ => None,
            })
        })
        .unwrap_err();
        assert!(
            unbounded.to_string().contains("maximum staleness"),
            "{unbounded}"
        );

        let unknown = json.replacen(
            r#""maxBodyBytes": 262144"#,
            r#""maxBodyBytes": 262144, "consumerPolicy": true"#,
            1,
        );
        assert!(RouterFileConfig::from_json(&unknown).is_err());
    }

    #[cfg(not(feature = "auth-agql"))]
    #[test]
    fn signed_role_scope_catalogue_requires_auth_agql_feature() {
        let json = FILE.replacen(
            r#""audiences": ["router"]"#,
            r#""audiences": ["router"],
            "roleScopeCatalogue": {
                "url": "https://identity.example/role-scopes",
                "audience": "resource-servers"
            }"#,
            1,
        );
        let error = RouterFileConfig::from_json(&json)
            .unwrap()
            .into_router_config_with(|name| {
                Ok((name == "PRODUCTS_SCHEMA_TOKEN").then(|| "Bearer secret".to_owned()))
            })
            .unwrap_err();
        assert!(error.to_string().contains("auth-agql"));
    }

    #[cfg(feature = "auth-agql")]
    #[test]
    fn hierarchical_file_matcher_requires_whole_segment_wildcards_in_exact_only_patterns() {
        let environment =
            |name: &str| Ok((name == "PRODUCTS_SCHEMA_TOKEN").then(|| "Bearer secret".to_owned()));
        for (syntax, invalid_pattern, valid_pattern, required, super_scope, ordinary) in [
            (
                "",
                "payments*",
                "payments.*",
                "payments.credentials.release",
                "root.admin",
                "orders.read",
            ),
            (
                r#""separator": ":", "wildcard": "**","#,
                "payments:account**:release",
                "payments:**:release",
                "payments:account:release",
                "root:admin",
                "orders:read",
            ),
        ] {
            let json = FILE.replacen(
                "\"authentication\":",
                &format!(
                    r#""scopeMatcher": {{
                        "kind": "hierarchical",
                        {syntax}
                        "superScopes": ["{super_scope}"],
                        "exactOnlyScopePatterns": ["{invalid_pattern}"]
                    }},
                    "authentication":"#,
                ),
                1,
            );
            let error = RouterFileConfig::from_json(&json)
                .unwrap()
                .into_router_config_with(environment)
                .unwrap_err();
            assert_eq!(error.kind(), RouterErrorKind::InvalidConfiguration);
            let message = error.to_string();
            assert!(message.contains("exactOnlyScopePatterns"), "{message}");
            assert!(message.contains(invalid_pattern), "{message}");
            assert!(message.contains("whole segment"), "{message}");

            let json = json.replace(invalid_pattern, valid_pattern);
            let config = RouterFileConfig::from_json(&json)
                .unwrap()
                .into_router_config_with(environment)
                .unwrap();
            assert!(config.scope_matcher.matches(super_scope, ordinary));
            assert!(!config.scope_matcher.matches(super_scope, required));
            assert!(!config.scope_matcher.matches(valid_pattern, required));
            assert!(config.scope_matcher.matches(required, required));
        }
    }

    #[cfg(feature = "auth-agql")]
    #[test]
    fn hierarchical_file_matcher_rejects_bare_wildcard_exact_only_pattern() {
        let json = FILE.replacen(
            "\"authentication\":",
            r#""scopeMatcher": {
                "kind": "hierarchical",
                "allowUniversalWildcard": true,
                "exactOnlyScopePatterns": ["*"]
            },
            "authentication":"#,
            1,
        );
        let error = RouterFileConfig::from_json(&json)
            .unwrap()
            .into_router_config_with(|name| {
                Ok((name == "PRODUCTS_SCHEMA_TOKEN").then(|| "Bearer secret".to_owned()))
            })
            .unwrap_err();
        assert!(error.to_string().contains("must not be the bare wildcard"));
    }

    #[test]
    fn file_authentication_allowed_algorithms_accepts_asymmetric_and_refuses_symmetric_or_empty() {
        let environment =
            |name: &str| Ok((name == "PRODUCTS_SCHEMA_TOKEN").then(|| "Bearer secret".to_owned()));

        let with_algs = |algs_json: &str| {
            let replaced = FILE.replacen(
                "\"audiences\": [\"router\"]",
                &format!("\"audiences\": [\"router\"], \"allowedAlgorithms\": {algs_json}"),
                1,
            );
            assert_ne!(replaced, FILE, "fixture must contain audiences field");
            replaced
        };

        // Valid asymmetric algorithm list builds cleanly.
        assert!(
            RouterFileConfig::from_json(&with_algs(r#"["RS256", "RS384", "ES256", "EdDSA"]"#))
                .unwrap()
                .into_router_config_with(environment)
                .is_ok()
        );

        // Empty list, symmetric HMAC, `none`, wrong case, and unknown names fail closed.
        for bad in [
            r#"[]"#,
            r#"["HS256"]"#,
            r#"["RS256", "HS512"]"#,
            r#"["none"]"#,
            r#"["ml-dsa-65"]"#,
            r#"["UNKNOWN"]"#,
        ] {
            let error = RouterFileConfig::from_json(&with_algs(bad))
                .unwrap()
                .into_router_config_with(environment)
                .unwrap_err();
            assert_eq!(
                error.kind(),
                RouterErrorKind::InvalidConfiguration,
                "expected InvalidConfiguration for {bad}"
            );
        }

        // RFC 9964 ML-DSA names require the opt-in `pqc` feature.
        for pq in [
            r#"["ML-DSA-44"]"#,
            r#"["ML-DSA-65"]"#,
            r#"["ML-DSA-87"]"#,
            r#"["RS256", "ML-DSA-65"]"#,
        ] {
            let result = RouterFileConfig::from_json(&with_algs(pq))
                .unwrap()
                .into_router_config_with(environment);
            #[cfg(feature = "pqc")]
            assert!(
                result.is_ok(),
                "expected `pqc` build to accept {pq}, got {:?}",
                result.err()
            );
            #[cfg(not(feature = "pqc"))]
            {
                let error = result.unwrap_err();
                assert_eq!(
                    error.kind(),
                    RouterErrorKind::InvalidConfiguration,
                    "expected InvalidConfiguration without `pqc` for {pq}"
                );
                assert!(
                    error.to_string().contains("pqc"),
                    "error for {pq} must mention `pqc` feature, got: {error}"
                );
            }
        }
    }
}
