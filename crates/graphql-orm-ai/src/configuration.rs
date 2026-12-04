//! Redacted GraphQL-managed AI configuration contracts.

use std::sync::Arc;

use agql_auth::AuthPrincipal;
use async_graphql::{Context, Enum, ErrorExtensions, InputObject, Object, SimpleObject};
use async_trait::async_trait;
use secrecy::SecretString;
use uuid::Uuid;

use crate::{
    AiContentProtectionMode, AiError, AiPricingCatalogService, AiPricingPolicyView, AiScope,
    AiScopeInput, CreateAiPricingPolicyInput,
};

/// Administrative configuration action evaluated by the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiConfigurationAction {
    /// Read redacted provider configuration.
    ReadProviderProfiles,
    /// Create or alter provider routing/endpoint metadata.
    ///
    /// On its own this does not permit changing the provider kind or endpoint
    /// of a profile that has a credential attached, because those fields
    /// decide where the credential is sent. That change also requires
    /// [`Self::ManageProviderCredentials`] for the same scope.
    ManageProviderProfiles,
    /// Store, rotate, or remove provider credentials, and change the provider
    /// kind or endpoint of a profile that has a credential attached.
    ManageProviderCredentials,
    /// Read content-protection readiness.
    ReadContentProtection,
    /// Change content-protection mode or key policy.
    ManageContentProtection,
    /// Read scope retention and purge settings.
    ReadRetention,
    /// Change scope retention and purge settings.
    ManageRetention,
    /// Read redacted budget policies.
    ReadBudgetPolicies,
    /// Create, alter, enable, or disable budget policies.
    ManageBudgetPolicies,
    /// Resolve a stranded budget reservation whose capacity can otherwise
    /// never leave the reserved column.
    ///
    /// This is deliberately separate from [`Self::ManageBudgetPolicies`]. It
    /// does not change a ceiling; it converts held capacity into an
    /// authoritative usage fact for one exact reservation. A host that does
    /// not recognize this action must return `false` and keep the surface
    /// closed.
    ManageBudgetReclamation,
    /// Read immutable provider/model pricing versions.
    ReadPricingCatalog,
    /// Append immutable provider/model pricing versions.
    ManagePricingCatalog,
}

/// Host-owned administrative authorization for GraphQL-managed AI settings.
/// Scope naming and wildcard semantics remain entirely in the host policy.
#[async_trait]
pub trait AiConfigurationAccessPolicy: Send + Sync {
    /// Returns whether the current principal may perform the exact action in
    /// the exact scope. Implementations must fail closed on dependency errors.
    async fn can_configure(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        action: AiConfigurationAction,
    ) -> bool;
}

/// Deployment-owned validation for configurable provider endpoints.
///
/// The library performs basic URL safety validation first: an `http` or
/// `https` URL with a host and no user information, query or fragment. Plain
/// `http` is accepted only for a loopback host (`127.0.0.0/8`, `::1` or
/// `localhost`, which provider clients resolve to loopback only) unless
/// [`Self::authorize_plaintext_endpoint`] opts in. This policy then enforces
/// network zones, allowed hosts/ports, local-provider rules, and any SSRF
/// protections specific to the deployment.
///
/// Providers ask the policy again immediately before every request, so a
/// policy can withdraw an endpoint without rebuilding the provider. String
/// authorization alone cannot prevent DNS rebinding; install an
/// [`AiProviderDnsResolver`] on the HTTP provider adapter or enforce outbound
/// network policy at the transport/network layer as well.
pub trait AiProviderEndpointPolicy: Send + Sync {
    /// Authorizes a normalized endpoint for a provider kind.
    fn authorize_endpoint(&self, provider_kind: AiProviderKindInput, normalized_url: &str) -> bool;

    /// Explicitly allows a plaintext `http` endpoint whose host is not
    /// loopback, such as a local-network model server.
    ///
    /// Requests, including any credential and all prompt content, then cross
    /// the network unencrypted. The default refuses every such endpoint.
    /// [`Self::authorize_endpoint`] must still approve the endpoint.
    fn authorize_plaintext_endpoint(
        &self,
        provider_kind: AiProviderKindInput,
        normalized_url: &str,
    ) -> bool {
        let _ = (provider_kind, normalized_url);
        false
    }
}

/// Host-owned DNS resolver and outbound socket-address policy for HTTP
/// provider adapters.
///
/// By default, HTTP provider adapters resolve hostnames through the system
/// resolver (with `localhost` pinned to loopback). Installing an
/// `AiProviderDnsResolver` through an adapter's `with_dns_resolver` method
/// replaces system DNS resolution for that adapter's HTTP client so the exact
/// [`std::net::SocketAddr`] values validated and returned by the host are the
/// addresses the TCP connector dials, without a second DNS lookup.
///
/// This closes the TOCTOU / DNS-rebinding window between host-side address
/// validation and outbound TCP connect. Redirects remain disabled on every
/// built-in HTTP provider client, and process proxy settings remain ignored
/// unless the host explicitly opts in with `with_environment_proxy`.
///
/// When a custom resolver is installed:
/// - `localhost` is routed through the resolver instead of the default
///   loopback override.
/// - For hostname endpoints, the resolver is consulted **per new connection**,
///   not per request. Idle pooled connections may still be reused after a host
///   revokes an address (up to the 60-second `pool_idle_timeout` cap installed
///   alongside a custom resolver, or while active on HTTP/2). To drop pooled
///   connections immediately upon revocation, withdraw the endpoint in
///   [`AiProviderEndpointPolicy`] or rebuild the adapter.
/// - For IP-literal endpoints (where the underlying HTTP connector skips DNS
///   resolution), the adapter validates the literal IP string through
///   [`Self::resolve_host`] immediately before every request (bounded by the
///   client connect timeout and before entity-reference freshness finalization)
///   and refuses the request unless the returned list is non-empty and
///   contains that exact IP.
/// - Returning an empty address list or an error refuses the connection
///   before any socket is opened. Resolver errors are mapped to
///   [`crate::ProviderError::EgressDenied`], [`crate::ProviderError::Rejected`],
///   or [`crate::ProviderError::Unavailable`] without forwarding free-form
///   error text.
/// - Enabling `with_environment_proxy` routes matching non-loopback requests
///   through the configured proxy, delegating target-host resolution and
///   address enforcement to the proxy: this resolver then checks **only the
///   proxy hostname**, and is **not consulted at all** if the proxy address is
///   an IP literal. Direct connections (loopback endpoints, `NO_PROXY` hosts,
///   or adapters without `with_environment_proxy`) continue to use this
///   resolver for the target host.
///
/// This trait does not enforce any hard-coded IP or CIDR policy on its own;
/// deployments define their own permitted network zones and SSRF rules.
/// Implementers should normalize every [`std::net::IpAddr`] with
/// [`std::net::IpAddr::to_canonical`] before classifying addresses (so
/// IPv4-mapped IPv6 literals such as `::ffff:127.0.0.1` and mapped AAAA
/// answers are classified as their canonical IPv4 addresses) and apply their
/// own policy to NAT64/6to4 embeddings.
#[async_trait]
pub trait AiProviderDnsResolver: Send + Sync {
    /// Resolves and validates `host`, returning the exact socket addresses the
    /// HTTP client may connect to.
    ///
    /// Port handling:
    /// - When the endpoint URL specifies an explicit port, the HTTP connector
    ///   overrides the port of each returned [`std::net::SocketAddr`] with the
    ///   URL's port.
    /// - When the endpoint URL has no explicit port, a returned port of `0` is
    ///   replaced by the scheme's default port (`443` for `https`, `80` for
    ///   `http`), whereas a **non-zero** port returned by the resolver is kept.
    ///   Resolvers that do not intend to override the port should return port
    ///   `0`.
    ///
    /// Returning an empty vector or an error refuses the connection without
    /// opening a socket. Normalize addresses with
    /// [`std::net::IpAddr::to_canonical`] before applying IP/CIDR policy.
    ///
    /// # Errors
    ///
    /// Return [`crate::ProviderError::EgressDenied`] when deployment policy
    /// refuses `host` or its resolved addresses,
    /// [`crate::ProviderError::Rejected`] to signal rejection, or
    /// [`crate::ProviderError::Unavailable`] for a transient resolution
    /// failure. Other error variants are mapped to
    /// [`crate::ProviderError::Unavailable`] without retaining message text.
    async fn resolve_host(
        &self,
        host: &str,
    ) -> Result<Vec<std::net::SocketAddr>, crate::ProviderError>;
}

#[derive(Clone, Copy)]
pub(crate) enum ProviderEndpointError {
    InvalidUrl,
    UnsafeShape,
}

/// Parses the endpoint shape shared by every configurable provider: `http`
/// or `https`, a host, and no user information, query or fragment. The
/// adapter path contract is checked separately.
pub(crate) fn parse_provider_endpoint(value: &str) -> Result<url::Url, ProviderEndpointError> {
    let mut url = url::Url::parse(value).map_err(|_| ProviderEndpointError::InvalidUrl)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(ProviderEndpointError::UnsafeShape);
    }
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

/// Returns whether an endpoint names a loopback host.
pub(crate) fn provider_endpoint_is_loopback(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => {
            address.is_loopback()
                || address
                    .to_ipv4_mapped()
                    .is_some_and(|address| address.is_loopback())
        }
        Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

/// Applies the transport rule and then the deployment policy to one parsed
/// endpoint. Used at configuration time, at provider construction and
/// before every provider request.
pub(crate) fn provider_endpoint_permitted(
    policy: &dyn AiProviderEndpointPolicy,
    provider_kind: AiProviderKindInput,
    url: &url::Url,
) -> bool {
    let normalized = url.as_str();
    let transport = match url.scheme() {
        "https" => true,
        "http" => {
            provider_endpoint_is_loopback(url)
                || policy.authorize_plaintext_endpoint(provider_kind, normalized)
        }
        _ => false,
    };
    transport && policy.authorize_endpoint(provider_kind, normalized)
}

/// Provider family accepted by GraphQL configuration.
///
/// Non-exhaustive: new provider families may be added in minor releases.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Enum)]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
#[non_exhaustive]
pub enum AiProviderKindInput {
    /// OpenAI native Responses API.
    OpenAi,
    /// Anthropic native API.
    Anthropic,
    /// xAI native API.
    Xai,
    /// Local/native Ollama API.
    Ollama,
    /// Explicit capability-profiled compatible endpoint.
    OpenAiCompatible,
    /// Deployment-registered installed local harness.
    LocalHarness,
    /// Explicit capability-profiled Chat Completions endpoint.
    ChatCompletions,
}

#[derive(Clone, Copy)]
pub(crate) enum ProviderEndpointPathContract {
    Origin,
    Exact,
}

impl ProviderEndpointPathContract {
    pub(crate) fn validate(self, url: &url::Url) -> Result<(), crate::AiProviderEndpointPathError> {
        use crate::AiProviderEndpointPathError;

        let path = url.path();
        let root = matches!(path, "" | "/");
        match self {
            Self::Origin if !root => Err(AiProviderEndpointPathError::OriginRequired),
            Self::Exact if root || path.len() > 2_048 => {
                Err(AiProviderEndpointPathError::ExactEndpointRequired)
            }
            _ => Ok(()),
        }
    }
}

impl AiProviderKindInput {
    pub(crate) const fn endpoint_path_contract(self) -> Option<ProviderEndpointPathContract> {
        match self {
            Self::Ollama => Some(ProviderEndpointPathContract::Origin),
            Self::Anthropic | Self::OpenAiCompatible | Self::ChatCompletions => {
                Some(ProviderEndpointPathContract::Exact)
            }
            Self::OpenAi | Self::Xai | Self::LocalHarness => None,
        }
    }

    /// Stable persistence/configuration value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::Xai => "xai",
            Self::Ollama => "ollama",
            Self::OpenAiCompatible => "openai_compatible",
            Self::LocalHarness => "local_harness",
            Self::ChatCompletions => "chat_completions",
        }
    }
}

/// Redacted provider profile. Credential references and values are omitted.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiProviderProfileView {
    /// Profile ID.
    pub id: Uuid,
    /// Scope kind.
    pub scope_kind: String,
    /// Scope ID.
    pub scope_id: String,
    /// Optional tenant boundary.
    pub tenant_id: Option<String>,
    /// Stable provider kind.
    pub provider_kind: String,
    /// Administrative display name.
    pub display_name: String,
    /// Reviewed endpoint; native providers omit it. This is administrative
    /// configuration and must not be exposed to untrusted model input.
    pub base_url: Option<String>,
    /// Reviewed OpenAI-compatible capability/retention profile when configured.
    pub openai_compatible: Option<AiOpenAiCompatibleProfileView>,
    /// Whether a credential reference is configured.
    pub credential_configured: bool,
    /// Whether routing may select this profile.
    pub enabled: bool,
    /// CAS version.
    pub row_version: i64,
    /// Update time in Unix seconds.
    pub updated_at: i64,
}

/// Redacted reviewed contract for an OpenAI-compatible provider profile.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiOpenAiCompatibleProfileView {
    /// Exact retention label required in every egress manifest.
    pub retention: String,
    /// Whether strict custom application tools are supported.
    pub custom_tools: bool,
    /// Whether parallel custom tool calls are supported.
    pub parallel_tool_calls: bool,
    /// Whether JSON-schema structured output is supported.
    pub structured_output: bool,
    /// Whether provider-retained response-ID continuation is supported.
    pub provider_retained_continuation: bool,
}

/// Redacted scope content-protection state.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiContentProtectionPolicyView {
    /// Scope kind.
    pub scope_kind: String,
    /// Scope ID.
    pub scope_id: String,
    /// Optional tenant boundary.
    pub tenant_id: Option<String>,
    /// Stable selected mode.
    pub protection_mode: String,
    /// Whether migration/re-protection is ready.
    pub ready: bool,
    /// CAS version.
    pub row_version: i64,
    /// Effective time in Unix seconds.
    pub effective_at: i64,
}

/// Redacted retention and purge settings for one application scope.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiRetentionPolicyView {
    /// Scope kind.
    pub scope_kind: String,
    /// Scope ID.
    pub scope_id: String,
    /// Optional tenant boundary.
    pub tenant_id: Option<String>,
    /// Optional message retention in seconds; absent means no automatic
    /// message-age purge is configured.
    pub message_retention_seconds: Option<i64>,
    /// Live-delta retention in seconds.
    pub delta_retention_seconds: i64,
    /// Raw provider/tool payload retention in seconds.
    pub raw_payload_retention_seconds: i64,
    /// Audit-fact retention in seconds.
    pub audit_retention_seconds: i64,
    /// Delay before deleted content may be physically purged, in seconds.
    pub deleted_content_purge_seconds: i64,
    /// Whether provider-persistent files must be deleted during purge.
    pub provider_file_delete_required: bool,
    /// Cross-session inbox-event retention in seconds.
    pub inbox_event_retention_seconds: i64,
    /// Most recent cross-session inbox events retained regardless of age.
    pub inbox_minimum_events: i64,
    /// CAS version.
    pub row_version: i64,
    /// Update time in Unix seconds.
    pub updated_at: i64,
}

/// Stable budget reset interval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Enum)]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiBudgetIntervalInput {
    /// Fixed UTC-aligned minute.
    Minute,
    /// Fixed UTC-aligned hour.
    Hour,
    /// Fixed UTC-aligned day.
    Day,
    /// UTC calendar month.
    Month,
    /// Never resets automatically.
    Lifetime,
}

impl AiBudgetIntervalInput {
    /// Stable persistence value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Minute => "minute",
            Self::Hour => "hour",
            Self::Day => "day",
            Self::Month => "month",
            Self::Lifetime => "lifetime",
        }
    }
}

/// Redacted scope/principal budget ceiling.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiBudgetPolicyView {
    /// Policy ID.
    pub id: Uuid,
    /// Exact scope kind.
    pub scope_kind: String,
    /// Exact scope ID.
    pub scope_id: String,
    /// Optional tenant boundary. Absence is a tenant wildcard for matching
    /// scope kind/ID and requires host authorization to manage.
    pub tenant_id: Option<String>,
    /// Optional exact principal kind; present only with principal subject.
    pub principal_kind: Option<String>,
    /// Optional exact principal subject; present only with principal kind.
    pub principal_subject: Option<String>,
    /// Stable reset interval.
    pub interval_kind: String,
    /// Maximum total input tokens.
    pub maximum_input_tokens: Option<i64>,
    /// Maximum output tokens.
    pub maximum_output_tokens: Option<i64>,
    /// Maximum tool units.
    pub maximum_tool_units: Option<i64>,
    /// Maximum image units.
    pub maximum_image_units: Option<i64>,
    /// Maximum deployment-defined cost microunits.
    pub maximum_cost_microunits: Option<i64>,
    /// Maximum provider runs/calls.
    pub maximum_runs: Option<i64>,
    /// Whether this policy participates in new reservations.
    pub enabled: bool,
    /// CAS version.
    pub row_version: i64,
    /// Update time in Unix seconds.
    pub updated_at: i64,
}

/// Observable capacity of one budget policy for its current period.
///
/// Reserved and committed amounts are both counted against the policy ceiling.
/// Reserved capacity that never reconciles is therefore indistinguishable from
/// spend, which is why the stranded-reservation counts below sit beside it.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiBudgetPolicyCapacityView {
    /// Policy ID.
    pub policy_id: Uuid,
    /// Stable reset interval.
    pub interval_kind: String,
    /// Whether the policy participates in new reservations.
    pub enabled: bool,
    /// Deterministic key of the period these amounts describe, absent when no
    /// counter row exists yet for the current period.
    pub period_key: Option<String>,
    /// Period start in Unix seconds, absent with `period_key`.
    pub period_started_at: Option<i64>,
    /// Period end in Unix seconds, absent with `period_key`.
    pub period_ends_at: Option<i64>,
    /// Input tokens currently held by unreconciled reservations.
    pub reserved_input_tokens: i64,
    /// Output tokens currently held by unreconciled reservations.
    pub reserved_output_tokens: i64,
    /// Tool units currently held by unreconciled reservations.
    pub reserved_tool_units: i64,
    /// Image units currently held by unreconciled reservations.
    pub reserved_image_units: i64,
    /// Cost microunits currently held by unreconciled reservations.
    pub reserved_cost_microunits: i64,
    /// Runs currently held by unreconciled reservations.
    pub reserved_runs: i64,
    /// Committed input tokens for the period.
    pub committed_input_tokens: i64,
    /// Committed output tokens for the period.
    pub committed_output_tokens: i64,
    /// Committed tool units for the period.
    pub committed_tool_units: i64,
    /// Committed image units for the period.
    pub committed_image_units: i64,
    /// Committed cost microunits for the period.
    pub committed_cost_microunits: i64,
    /// Committed runs for the period.
    pub committed_runs: i64,
    /// Configured input-token ceiling.
    pub maximum_input_tokens: Option<i64>,
    /// Configured output-token ceiling.
    pub maximum_output_tokens: Option<i64>,
    /// Configured tool-unit ceiling.
    pub maximum_tool_units: Option<i64>,
    /// Configured image-unit ceiling.
    pub maximum_image_units: Option<i64>,
    /// Configured cost ceiling in microunits.
    pub maximum_cost_microunits: Option<i64>,
    /// Configured run ceiling.
    pub maximum_runs: Option<i64>,
}

/// One unreconciled budget reservation visible to budget administration.
///
/// It carries capacity accounting and durable run linkage only: never a
/// prompt, transcript, provider payload, principal identity, or credential.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiBudgetReservationCapacityView {
    /// Reservation ID.
    pub id: Uuid,
    /// Owning run.
    pub run_id: Uuid,
    /// Stable reservation state: `reserved`, `uncertain`, or `committed`
    /// after reclamation.
    pub state: String,
    /// Reservation expiry in Unix seconds.
    pub expires_at: i64,
    /// Creation time in Unix seconds.
    pub created_at: i64,
    /// Whether the reservation's expiry has passed.
    pub expired: bool,
    /// Whether the owning run reached a terminal state.
    pub run_terminal: bool,
    /// Whether the deployment is enabled and the durable time/run conditions
    /// make this reservation a reclamation candidate. The mutation separately
    /// rechecks current authorization, recent MFA, exact CAS, scope and stored
    /// graph integrity; this field grants no authority and does not predict
    /// those later checks.
    pub reclaimable: bool,
    /// Input tokens originally reserved. These count as held capacity only
    /// while the reservation is unresolved.
    pub reserved_input_tokens: i64,
    /// Output tokens originally reserved. These count as held capacity only
    /// while the reservation is unresolved.
    pub reserved_output_tokens: i64,
    /// Tool units originally reserved. These count as held capacity only
    /// while the reservation is unresolved.
    pub reserved_tool_units: i64,
    /// Image units originally reserved. These count as held capacity only
    /// while the reservation is unresolved.
    pub reserved_image_units: i64,
    /// Cost microunits originally reserved. These count as held capacity only
    /// while the reservation is unresolved.
    pub reserved_cost_microunits: i64,
    /// Runs originally reserved. These count as held capacity only while the
    /// reservation is unresolved.
    pub reserved_runs: i64,
    /// CAS version required to reclaim it.
    pub row_version: i64,
}

/// Bounded capacity and stranded-reservation report for one exact scope.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiBudgetScopeCapacityView {
    /// Current-period capacity for every policy bound to the exact scope.
    pub policies: Vec<AiBudgetPolicyCapacityView>,
    /// Reservations in state `uncertain` for the scope within the bounded
    /// read window.
    pub uncertain_reservation_count: i64,
    /// Reservations in state `reserved` for the scope within the bounded read
    /// window.
    pub reserved_reservation_count: i64,
    /// Unreconciled reservations whose expiry has already passed.
    pub expired_reservation_count: i64,
    /// Unreconciled reservations meeting the deployment and durable time/run
    /// candidate conditions. Mutation authorization and CAS are separate.
    pub reclaimable_reservation_count: i64,
    /// Oldest unreconciled reservations first, bounded by the read window.
    pub reservations: Vec<AiBudgetReservationCapacityView>,
    /// Whether the bounded read window was filled, making every count above a
    /// lower bound rather than an exact total.
    pub truncated: bool,
}

/// Exact one-shot privileged reclamation of one stranded reservation.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct ReclaimAiBudgetReservationInput {
    /// Exact scope the reservation must belong to.
    pub scope: AiScopeInput,
    /// Reservation to resolve.
    pub reservation_id: Uuid,
    /// Expected reservation CAS version.
    pub expected_version: i64,
}

/// Provider profile CAS upsert.
#[derive(InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct UpsertAiProviderProfileInput {
    /// Existing profile ID, or absent to create.
    pub id: Option<Uuid>,
    /// Owning scope.
    pub scope: AiScopeInput,
    /// Provider family.
    pub provider_kind: AiProviderKindInput,
    /// Administrative display name.
    pub display_name: String,
    /// Endpoint for explicitly configurable providers. Ollama requires an
    /// origin with a root path. OpenAI-compatible and Chat Completions
    /// require a non-root path of at most 2048 bytes.
    pub base_url: Option<String>,
    /// Required reviewed contract only for `OpenAiCompatible` profiles.
    pub openai_compatible: Option<AiOpenAiCompatibleProfileInput>,
    /// Enable routing after all other policy gates pass.
    pub enabled: bool,
    /// Expected CAS version for an update.
    pub expected_version: Option<i64>,
}

/// Reviewed GraphQL configuration for an OpenAI-compatible profile.
#[derive(InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiOpenAiCompatibleProfileInput {
    /// Exact provider retention label used by egress policy.
    pub retention: String,
    /// Permit strict custom application tools.
    pub custom_tools: bool,
    /// Permit parallel custom tool calls.
    pub parallel_tool_calls: bool,
    /// Permit JSON-schema structured output.
    pub structured_output: bool,
    /// Permit provider-retained response-ID continuation.
    pub provider_retained_continuation: bool,
}

/// Credential rotation input. This type deliberately does not derive `Debug`,
/// `Clone`, serialization, or equality.
#[derive(InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SetAiProviderCredentialInput {
    /// Provider profile.
    pub profile_id: Uuid,
    /// Provider credential plaintext. It is converted to [`SecretString`]
    /// immediately in the resolver and must never be persisted in this form.
    ///
    /// Marked `#[graphql(secret)]` so `async-graphql`'s `Logger` and `Tracing`
    /// extensions redact it. Upstream `async_graphql::extensions::OpenTelemetry`
    /// still records raw `graphql.variables` and `graphql.source` in spans at
    /// span start; hosts must not enable that extension on schemas composing
    /// this root or must scrub those attributes before export.
    #[graphql(secret)]
    pub credential: String,
    /// Expected provider-profile CAS version.
    pub expected_version: i64,
}

/// Credential removal input.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct RemoveAiProviderCredentialInput {
    /// Provider profile.
    pub profile_id: Uuid,
    /// Expected provider-profile CAS version.
    pub expected_version: i64,
}

/// Content-protection policy CAS input.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SetAiContentProtectionPolicyInput {
    /// Owning scope.
    pub scope: AiScopeInput,
    /// Database-managed or application-level envelope encryption.
    pub mode: AiContentProtectionModeInput,
    /// Non-secret key-policy reference for application encryption.
    pub key_policy_reference: Option<String>,
    /// Expected CAS version, or absent to create.
    pub expected_version: Option<i64>,
}

/// Scope retention-policy CAS input.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SetAiRetentionPolicyInput {
    /// Owning scope.
    pub scope: AiScopeInput,
    /// Optional message retention in seconds.
    pub message_retention_seconds: Option<i64>,
    /// Live-delta retention in seconds.
    pub delta_retention_seconds: i64,
    /// Raw provider/tool payload retention in seconds.
    pub raw_payload_retention_seconds: i64,
    /// Audit-fact retention in seconds.
    pub audit_retention_seconds: i64,
    /// Delay before deleted content may be physically purged, in seconds.
    pub deleted_content_purge_seconds: i64,
    /// Require provider-persistent file deletion during purge.
    pub provider_file_delete_required: bool,
    /// Cross-session inbox-event retention in seconds.
    pub inbox_event_retention_seconds: i64,
    /// Most recent cross-session inbox events retained regardless of age.
    pub inbox_minimum_events: i64,
    /// Expected CAS version, or absent to create.
    pub expected_version: Option<i64>,
}

/// Budget-policy CAS create/update input.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct UpsertAiBudgetPolicyInput {
    /// Existing policy ID, or absent to create.
    pub id: Option<Uuid>,
    /// Exact owning scope. On update this immutable binding must match.
    pub scope: AiScopeInput,
    /// Optional exact principal kind. Kind and subject must be supplied or
    /// omitted together and are immutable after creation.
    pub principal_kind: Option<String>,
    /// Optional exact principal subject.
    pub principal_subject: Option<String>,
    /// Reset interval, immutable after creation.
    pub interval: AiBudgetIntervalInput,
    /// Optional total input-token ceiling.
    pub maximum_input_tokens: Option<i64>,
    /// Optional output-token ceiling.
    pub maximum_output_tokens: Option<i64>,
    /// Optional tool-unit ceiling.
    pub maximum_tool_units: Option<i64>,
    /// Optional image-unit ceiling.
    pub maximum_image_units: Option<i64>,
    /// Optional deployment-defined cost ceiling in microunits.
    pub maximum_cost_microunits: Option<i64>,
    /// Optional provider run/call ceiling.
    pub maximum_runs: Option<i64>,
    /// Whether this policy participates in new reservations.
    pub enabled: bool,
    /// Expected CAS version for an update; absent on create.
    pub expected_version: Option<i64>,
}

/// GraphQL content-protection mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Enum)]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiContentProtectionModeInput {
    /// Deployment database/storage encryption at rest.
    DatabaseManaged,
    /// Application-level authenticated encryption before ORM persistence.
    ApplicationEncrypted,
}

impl From<AiContentProtectionModeInput> for AiContentProtectionMode {
    fn from(value: AiContentProtectionModeInput) -> Self {
        match value {
            AiContentProtectionModeInput::DatabaseManaged => Self::DatabaseManaged,
            AiContentProtectionModeInput::ApplicationEncrypted => Self::ApplicationEncrypted,
        }
    }
}

/// Authenticated configuration backend.
///
/// Implementations must enforce administrative authorization and scope/tenant
/// isolation for every method. Mutations must use CAS, append a redacted audit
/// event, and require current recent MFA for credential, content-protection,
/// retention, and budget-policy changes. A failed audit append fails the
/// mutation.
#[async_trait]
pub trait AiConfigurationService: Send + Sync {
    /// Lists at most 100 visible redacted profiles for a scope.
    async fn provider_profiles(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Vec<AiProviderProfileView>, AiError>;

    /// Loads the redacted content-protection state for a visible scope.
    async fn content_protection_policy(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Option<AiContentProtectionPolicyView>, AiError>;

    /// Loads the redacted retention state for a visible scope.
    async fn retention_policy(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Option<AiRetentionPolicyView>, AiError>;

    /// Lists at most 100 redacted budget policies for one exact scope.
    async fn budget_policies(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Vec<AiBudgetPolicyView>, AiError>;

    /// Creates or CAS-updates a provider profile and audits the change.
    ///
    /// Requires [`AiConfigurationAction::ManageProviderProfiles`]. An update
    /// that changes the provider kind or normalized endpoint of a profile with
    /// an attached credential must also require
    /// [`AiConfigurationAction::ManageProviderCredentials`] for the profile's
    /// scope and keep the credential only when both are granted.
    ///
    /// # Errors
    ///
    /// Implementations return [`AiError::Forbidden`] when either required
    /// action is denied, [`AiError::RecentMfaRequired`] without current MFA,
    /// [`AiError::Conflict`] for a stale version or scope mismatch, and
    /// [`AiError::InvalidInput`] for invalid profile data.
    async fn upsert_provider_profile(
        &self,
        principal: &AuthPrincipal,
        input: UpsertAiProviderProfileInput,
    ) -> Result<AiProviderProfileView, AiError>;

    /// Stores/rotates a credential through [`crate::AiSecretStore`], updates
    /// only its reference transactionally, and audits without the reference.
    async fn set_provider_credential(
        &self,
        principal: &AuthPrincipal,
        profile_id: Uuid,
        credential: SecretString,
        expected_version: i64,
    ) -> Result<AiProviderProfileView, AiError>;

    /// Removes/revokes a credential reference and audits the change.
    async fn remove_provider_credential(
        &self,
        principal: &AuthPrincipal,
        input: RemoveAiProviderCredentialInput,
    ) -> Result<AiProviderProfileView, AiError>;

    /// Creates or CAS-updates required scope content protection.
    async fn set_content_protection_policy(
        &self,
        principal: &AuthPrincipal,
        input: SetAiContentProtectionPolicyInput,
    ) -> Result<AiContentProtectionPolicyView, AiError>;

    /// Creates or CAS-updates required scope retention and purge settings.
    async fn set_retention_policy(
        &self,
        principal: &AuthPrincipal,
        input: SetAiRetentionPolicyInput,
    ) -> Result<AiRetentionPolicyView, AiError>;

    /// Creates or CAS-updates a budget policy and appends a redacted audit in
    /// the same transaction.
    async fn upsert_budget_policy(
        &self,
        principal: &AuthPrincipal,
        input: UpsertAiBudgetPolicyInput,
    ) -> Result<AiBudgetPolicyView, AiError>;

    /// Reports bounded reserved/committed capacity and stranded reservations
    /// for one exact scope.
    ///
    /// The default implementation fails closed so an existing backend does not
    /// gain a budget-observability surface implicitly.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the backend implements
    /// the surface; implementations return [`AiError::Forbidden`] for a denied
    /// read and a safe library error for persistence failure.
    async fn budget_scope_capacity(
        &self,
        _principal: &AuthPrincipal,
        _scope: AiScope,
    ) -> Result<AiBudgetScopeCapacityView, AiError> {
        Err(AiError::InvalidConfiguration(
            "budget capacity reporting is not implemented by this service".to_owned(),
        ))
    }

    /// Resolves one expired stranded reservation by committing the capacity it
    /// already holds as authoritative usage, and audits the decision.
    ///
    /// This never proves that the provider was not reached. It commits the
    /// held estimate, which can only over-count, so that capacity stops being
    /// unreachable. The default implementation fails closed.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the backend implements
    /// and the deployment enables the surface, [`AiError::RecentMfaRequired`]
    /// without current recent MFA, [`AiError::Forbidden`] for a denied action,
    /// [`AiError::NotFound`] for an unknown reservation or one outside the
    /// exact scope, and [`AiError::Conflict`] when the reservation is already
    /// resolved, has not expired long enough, still has an active run, or
    /// fails its CAS.
    async fn reclaim_budget_reservation(
        &self,
        _principal: &AuthPrincipal,
        _input: ReclaimAiBudgetReservationInput,
    ) -> Result<AiBudgetReservationCapacityView, AiError> {
        Err(AiError::InvalidConfiguration(
            "budget reservation reclamation is not implemented by this service".to_owned(),
        ))
    }
}

/// Composable redacted configuration query root.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiConfigurationQueryRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiConfigurationQueryRoot {
    /// Lists bounded redacted provider profiles.
    async fn ai_provider_profiles(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
    ) -> async_graphql::Result<Vec<AiProviderProfileView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let profiles = configuration_service(context)?
            .provider_profiles(&principal, scope.into())
            .await
            .map_err(extend)?;
        if profiles.len() > 100 {
            return Err(AiError::InvalidConfiguration(
                "configuration service returned an unbounded profile list".to_owned(),
            )
            .extend());
        }
        Ok(profiles)
    }

    /// Loads redacted scope content-protection readiness.
    async fn ai_content_protection_policy(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
    ) -> async_graphql::Result<Option<AiContentProtectionPolicyView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        configuration_service(context)?
            .content_protection_policy(&principal, scope.into())
            .await
            .map_err(extend)
    }

    /// Loads redacted scope retention and purge settings.
    async fn ai_retention_policy(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
    ) -> async_graphql::Result<Option<AiRetentionPolicyView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        configuration_service(context)?
            .retention_policy(&principal, scope.into())
            .await
            .map_err(extend)
    }

    /// Lists bounded redacted budget policies for one exact scope.
    async fn ai_budget_policies(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
    ) -> async_graphql::Result<Vec<AiBudgetPolicyView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let policies = configuration_service(context)?
            .budget_policies(&principal, scope.into())
            .await
            .map_err(extend)?;
        if policies.len() > 100 {
            return Err(AiError::InvalidConfiguration(
                "configuration service returned an unbounded budget-policy list".to_owned(),
            )
            .extend());
        }
        Ok(policies)
    }

    /// Reports bounded budget capacity and stranded reservations for a scope.
    ///
    /// Reserved capacity counts against the ceiling exactly like committed
    /// usage, so a host should alarm on a rising unreconciled reservation
    /// count before it becomes a refusal to serve.
    async fn ai_budget_scope_capacity(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
    ) -> async_graphql::Result<AiBudgetScopeCapacityView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        configuration_service(context)?
            .budget_scope_capacity(&principal, scope.into())
            .await
            .map_err(extend)
    }

    /// Lists bounded immutable pricing versions for one exact route.
    async fn ai_pricing_policies(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        provider_kind: AiProviderKindInput,
        provider_model: String,
    ) -> async_graphql::Result<Vec<AiPricingPolicyView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let policies = pricing_catalog_service(context)?
            .pricing_policies(&principal, scope.into(), provider_kind, provider_model)
            .await
            .map_err(extend)?;
        if policies.len() > 100 {
            return Err(AiError::InvalidConfiguration(
                "pricing catalog returned an unbounded version list".to_owned(),
            )
            .extend());
        }
        Ok(policies)
    }
}

/// Composable configuration mutation root.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiConfigurationMutationRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiConfigurationMutationRoot {
    /// Creates or CAS-updates a provider profile.
    async fn upsert_ai_provider_profile(
        &self,
        context: &Context<'_>,
        input: UpsertAiProviderProfileInput,
    ) -> async_graphql::Result<AiProviderProfileView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        configuration_service(context)?
            .upsert_provider_profile(&principal, input)
            .await
            .map_err(extend)
    }

    /// Stores or rotates a provider credential; no secret value/reference is
    /// returned.
    ///
    /// Hosts must not enable `async_graphql::extensions::OpenTelemetry` on
    /// schemas composing this root without scrubbing `graphql.variables` and
    /// `graphql.source`, because that upstream extension records raw request
    /// variables in span attributes before redaction.
    async fn set_ai_provider_credential(
        &self,
        context: &Context<'_>,
        input: SetAiProviderCredentialInput,
    ) -> async_graphql::Result<AiProviderProfileView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let credential = SecretString::from(input.credential);
        configuration_service(context)?
            .set_provider_credential(
                &principal,
                input.profile_id,
                credential,
                input.expected_version,
            )
            .await
            .map_err(extend)
    }

    /// Removes/revokes a provider credential.
    async fn remove_ai_provider_credential(
        &self,
        context: &Context<'_>,
        input: RemoveAiProviderCredentialInput,
    ) -> async_graphql::Result<AiProviderProfileView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        configuration_service(context)?
            .remove_provider_credential(&principal, input)
            .await
            .map_err(extend)
    }

    /// Sets required per-scope content protection.
    async fn set_ai_content_protection_policy(
        &self,
        context: &Context<'_>,
        input: SetAiContentProtectionPolicyInput,
    ) -> async_graphql::Result<AiContentProtectionPolicyView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        configuration_service(context)?
            .set_content_protection_policy(&principal, input)
            .await
            .map_err(extend)
    }

    /// Sets required per-scope retention and purge settings.
    async fn set_ai_retention_policy(
        &self,
        context: &Context<'_>,
        input: SetAiRetentionPolicyInput,
    ) -> async_graphql::Result<AiRetentionPolicyView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        configuration_service(context)?
            .set_retention_policy(&principal, input)
            .await
            .map_err(extend)
    }

    /// Creates or CAS-updates a budget policy.
    async fn upsert_ai_budget_policy(
        &self,
        context: &Context<'_>,
        input: UpsertAiBudgetPolicyInput,
    ) -> async_graphql::Result<AiBudgetPolicyView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        configuration_service(context)?
            .upsert_budget_policy(&principal, input)
            .await
            .map_err(extend)
    }

    /// Resolves one expired stranded budget reservation.
    ///
    /// The reserved amounts are committed as authoritative usage. That can
    /// over-count and never under-counts, and it does not create headroom: the
    /// reserved column falls by exactly the amount the committed column rises.
    /// It exists so held capacity is accountable and reportable instead of
    /// permanently unreachable.
    async fn reclaim_ai_budget_reservation(
        &self,
        context: &Context<'_>,
        input: ReclaimAiBudgetReservationInput,
    ) -> async_graphql::Result<AiBudgetReservationCapacityView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        configuration_service(context)?
            .reclaim_budget_reservation(&principal, input)
            .await
            .map_err(extend)
    }

    /// Appends one immediately effective immutable pricing version.
    async fn create_ai_pricing_policy(
        &self,
        context: &Context<'_>,
        input: CreateAiPricingPolicyInput,
    ) -> async_graphql::Result<AiPricingPolicyView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        pricing_catalog_service(context)?
            .create_pricing_policy(&principal, input)
            .await
            .map_err(extend)
    }
}

fn configuration_service(
    context: &Context<'_>,
) -> async_graphql::Result<Arc<dyn AiConfigurationService>> {
    context
        .data_opt::<Arc<dyn AiConfigurationService>>()
        .cloned()
        .ok_or_else(|| {
            AiError::InvalidConfiguration("AI configuration service is missing".to_owned()).extend()
        })
}

fn pricing_catalog_service(
    context: &Context<'_>,
) -> async_graphql::Result<Arc<dyn AiPricingCatalogService>> {
    context
        .data_opt::<Arc<dyn AiPricingCatalogService>>()
        .cloned()
        .ok_or_else(|| {
            AiError::InvalidConfiguration("AI pricing catalog service is missing".to_owned())
                .extend()
        })
}

fn extend(error: AiError) -> async_graphql::Error {
    error.extend()
}
