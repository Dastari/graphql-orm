//! Provider-neutral AI harness control-plane contracts, traits, and GraphQL roots.
//!
//! This module implements Phase 1 of ADR-0016 as a strictly additive,
//! host-owned opt-in surface with no ORM persistence or
//! [`crate::AI_SCHEMA_MODULE_VERSION`] changes:
//!
//! - Driver identity ([`AiHarnessDriverKind`]) separated from per-account
//!   instance identity ([`AiHarnessInstanceId`]) and explicit per-instance
//!   usage-access consent ([`AiHarnessUsageAccess`]);
//! - Informational harness discovery ([`AiHarnessDiscoveryService`]);
//! - Typed model and option catalogs ([`AiHarnessModelCatalogService`],
//!   [`AiProviderOptionDescriptor`]);
//! - Maintenance/update advisories and admin-gated reviewed updates
//!   ([`AiHarnessMaintenanceService`], [`AiHarnessUpdateArgvPlan`]);
//! - Redacted account status and interactive login flows with strictly
//!   external credential custody ([`AiHarnessAccountService`]);
//! - Lightweight quota/plan-limit snapshots, deterministic sparse updates,
//!   transient-failure retention, and multi-instance pooling
//!   ([`AiHarnessQuotaService`], [`apply_quota_update`],
//!   [`resolve_quota_after_probe`], [`pool_harness_quotas`]);
//! - Composable GraphQL roots ([`AiHarnessQueryRoot`],
//!   [`AiHarnessMutationRoot`]) registered as AI control-plane roots so
//!   model-invoked tools cannot reach them.
//!
//! # Security boundaries
//!
//! - Discovery and catalog metadata are informational only and grant no
//!   execution, egress, approval, or tool authority.
//! - Raw OAuth tokens, refresh tokens, API keys, session cookies, and OAuth
//!   callback codes are never persisted in the ORM database or returned by any
//!   control-plane view.
//! - Interactive browser URLs allow `https://` and loopback-only `http://`
//!   (`127.0.0.1`, `[::1]`, `localhost`) with no userinfo; device-code
//!   verification URLs require `https://`.
//! - Self-update execution accepts no user-supplied command or arguments,
//!   binds `Npm`/`Mise` plans to their exact updater basenames, rejects shell
//!   interpreters and common launchers/interpreters, and requires verified
//!   post-update version and binary SHA-256 evidence.
//! - [`AiHarnessQueryRoot`] and [`AiHarnessMutationRoot`] enforce
//!   [`AiHarnessControlPlaneAccessPolicy`] from the GraphQL schema context and
//!   fail closed when absent or denied. List and pooled queries
//!   (`aiHarnesses`, `aiHarnessQuotas`, `aiHarnessPooledQuota`) authorize
//!   scope-level listing with `instance_id == None` first, then filter every
//!   returned instance with `Some(&instance_id)` and drop denied rows before
//!   validation or pooling.
//! - Live sign-in material (`Browser` URLs, `DeviceCode` user codes,
//!   `Credentials` prompts, and `Terminal` excerpts) is projected only to
//!   principals authorized for
//!   [`AiHarnessControlPlaneAction::ManageAccountAuth`]. Drivers must never
//!   place URLs, device user codes, prompts, or terminal output in
//!   [`AiHarnessAuthFlowState::status_message`].
//! - Secret-bearing GraphQL inputs (`callbackPayload`, credential `entries`
//!   and `value`) are marked `#[graphql(secret)]` so `async-graphql`'s
//!   `Logger` and `Tracing` extensions redact them. Upstream
//!   `async_graphql::extensions::OpenTelemetry`, however, records raw
//!   `graphql.variables` and `graphql.source` attributes at span start, so
//!   hosts must not enable that extension on schemas composing these roots or
//!   must scrub those span attributes before export.

mod account;
mod catalog;
mod discovery;
mod graphql;
mod maintenance;
mod quota;

use std::collections::BTreeMap;
use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex};

use agql_auth::AuthPrincipal;
use async_graphql::Enum;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use crate::{AiError, AiScope};

pub use account::{
    AiHarnessAccountService, AiHarnessAccountStatusView, AiHarnessAuthCallbackSubmission,
    AiHarnessAuthCredentialEntry, AiHarnessAuthFlowState, AiHarnessAuthFlowStateView,
    AiHarnessAuthFlowStatus, AiHarnessAuthInteraction, AiHarnessAuthInteractionKind,
    AiHarnessAuthInteractionView, AiHarnessCredentialFieldDescriptor, AiHarnessCredentialFieldKind,
    AiHarnessCredentialOwner,
};
pub use catalog::{
    AiHarnessModelCapabilitiesView, AiHarnessModelCatalogEntry, AiHarnessModelCatalogEntryView,
    AiHarnessModelCatalogService, AiProviderOptionChoice, AiProviderOptionDescriptor,
    AiProviderOptionDescriptorView, AiProviderOptionKind, AiProviderOptionRole,
};
pub use discovery::{
    AiHarnessCapabilitiesView, AiHarnessDiscoveryService, AiHarnessReadiness,
    AiInstalledHarnessView,
};
pub use graphql::{
    AiHarnessMutationRoot, AiHarnessQueryRoot, ApplyAiHarnessUpdateInput,
    CancelAiHarnessAuthFlowInput, SetAiHarnessUsageAccessInput, SignOutAiHarnessAccountInput,
    StartAiHarnessAuthFlowInput, SubmitAiHarnessAuthCallbackInput,
    SubmitAiHarnessAuthCredentialFieldInput, SubmitAiHarnessAuthCredentialsInput,
};
pub use maintenance::{
    AiHarnessInstallOrigin, AiHarnessMaintenanceService, AiHarnessUpdateAdvisory,
    AiHarnessUpdateArgvPlan, AiHarnessUpdateOutcome,
};
pub use quota::{
    AiHarnessPooledQuotaView, AiHarnessPooledQuotaWindowView, AiHarnessQuotaService,
    AiHarnessQuotaSnapshot, AiHarnessQuotaUpdate, AiPooledQuotaInstanceWindowView, AiQuotaPatch,
    AiQuotaResetCreditsView, AiQuotaUnavailableReason, AiQuotaWindow, AiQuotaWindowKind,
    apply_quota_update, pool_harness_quotas, resolve_quota_after_probe,
};

/// Maximum number of harness instances accepted in one control-plane response
/// or pooling calculation.
pub const MAX_AI_HARNESS_INSTANCES: usize = 64;
/// Maximum number of model catalog entries accepted for one harness instance.
pub const MAX_AI_HARNESS_MODELS: usize = 256;
/// Maximum number of provider option descriptors on one model entry.
pub const MAX_AI_HARNESS_MODEL_OPTIONS: usize = 32;
/// Maximum number of choices on one select option descriptor.
pub const MAX_AI_HARNESS_OPTION_CHOICES: usize = 64;
/// Maximum aggregate option descriptors across all models returned for one
/// harness catalog query.
pub const MAX_AI_HARNESS_CATALOG_TOTAL_OPTIONS: usize = 1_024;
/// Maximum aggregate select choices across all models returned for one
/// harness catalog query.
pub const MAX_AI_HARNESS_CATALOG_TOTAL_CHOICES: usize = 4_096;
/// Maximum number of quota windows on one harness quota snapshot.
pub const MAX_AI_HARNESS_QUOTA_WINDOWS: usize = 64;
/// Maximum number of model IDs scoping one quota window.
pub const MAX_AI_HARNESS_QUOTA_MODEL_IDS: usize = 64;
/// Maximum number of credential fields in one interactive credential prompt.
pub const MAX_AI_HARNESS_CREDENTIAL_FIELDS: usize = 16;
/// Maximum UTF-8 bytes accepted in a redacted terminal-auth output excerpt.
pub const MAX_AI_HARNESS_TERMINAL_OUTPUT_BYTES: usize = 16 * 1024;
/// Maximum UTF-8 bytes accepted for a driver kind identifier.
pub const MAX_AI_HARNESS_DRIVER_KIND_BYTES: usize = 64;
/// Maximum UTF-8 bytes accepted for a harness instance or option identifier.
pub const MAX_AI_HARNESS_IDENTIFIER_BYTES: usize = 128;
/// Maximum UTF-8 bytes accepted for a display label, version, or status line.
pub const MAX_AI_HARNESS_DISPLAY_BYTES: usize = 256;
/// Maximum UTF-8 bytes accepted for a display-only manual command string or
/// one fixed updater argument.
pub const MAX_AI_HARNESS_COMMAND_BYTES: usize = 512;
/// Maximum number of arguments in a reviewed update argv plan.
pub const MAX_AI_HARNESS_UPDATE_ARGV: usize = 32;
/// Maximum UTF-8 bytes accepted for an auth interaction URL.
pub const MAX_AI_HARNESS_URL_BYTES: usize = 2_048;
/// Maximum UTF-8 bytes accepted for a write-only callback or credential value.
pub const MAX_AI_HARNESS_SECRET_INPUT_BYTES: usize = 16 * 1024;

/// Validated lowercase identifier for an AI harness driver family.
///
/// Separates the harness family (for example `codex`, `claude_code`,
/// `antigravity`, `grok_acp`, or a deployment-registered custom driver) from
/// individual configured account/profile instances ([`AiHarnessInstanceId`]).
///
/// This identifier is discovery/configuration metadata only and proves neither
/// installation nor execution authority.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AiHarnessDriverKind(String);

impl AiHarnessDriverKind {
    /// Canonical driver kind string for Codex CLI harnesses.
    pub const CODEX: &'static str = "codex";
    /// Canonical driver kind string for Claude Code CLI harnesses.
    pub const CLAUDE_CODE: &'static str = "claude_code";
    /// Canonical driver kind string for Antigravity CLI harnesses.
    pub const ANTIGRAVITY: &'static str = "antigravity";
    /// Canonical driver kind string for Grok ACP harnesses.
    pub const GROK_ACP: &'static str = "grok_acp";

    /// Creates a validated driver kind identifier.
    ///
    /// Accepted values are 1..=64 ASCII bytes, start with a lowercase letter or
    /// digit, and contain only lowercase ASCII letters, digits, `_`, or `-`.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] when `value` is empty, exceeds
    /// [`MAX_AI_HARNESS_DRIVER_KIND_BYTES`], or contains disallowed characters.
    pub fn new(value: impl Into<String>) -> Result<Self, AiError> {
        let value = value.into();
        validate_driver_kind(&value)?;
        Ok(Self(value))
    }

    /// Returns the well-known `codex` driver kind.
    pub fn codex() -> Self {
        Self(Self::CODEX.to_owned())
    }

    /// Returns the well-known `claude_code` driver kind.
    pub fn claude_code() -> Self {
        Self(Self::CLAUDE_CODE.to_owned())
    }

    /// Returns the well-known `antigravity` driver kind.
    pub fn antigravity() -> Self {
        Self(Self::ANTIGRAVITY.to_owned())
    }

    /// Returns the well-known `grok_acp` driver kind.
    pub fn grok_acp() -> Self {
        Self(Self::GROK_ACP.to_owned())
    }

    /// Returns the validated driver kind string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for AiHarnessDriverKind {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for AiHarnessDriverKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl TryFrom<String> for AiHarnessDriverKind {
    type Error = AiError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<AiHarnessDriverKind> for String {
    fn from(value: AiHarnessDriverKind) -> Self {
        value.0
    }
}

/// Validated identifier for one isolated harness instance (account/profile).
///
/// Distinct instances of the same [`AiHarnessDriverKind`] carry separate
/// credentials, isolated profile directories, and independent quota windows.
///
/// Accepted values are 1..=128 ASCII bytes, start with an ASCII alphanumeric
/// character, contain only ASCII alphanumeric characters, `_`, `-`, `.`, or
/// `:`, and never contain `..`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AiHarnessInstanceId(String);

impl AiHarnessInstanceId {
    /// Creates a validated harness instance identifier.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] when `value` is empty, exceeds
    /// [`MAX_AI_HARNESS_IDENTIFIER_BYTES`], contains `..`, or includes
    /// disallowed characters.
    pub fn new(value: impl Into<String>) -> Result<Self, AiError> {
        let value = value.into();
        validate_instance_id(&value)?;
        Ok(Self(value))
    }

    /// Returns the validated instance identifier string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for AiHarnessInstanceId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for AiHarnessInstanceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl TryFrom<String> for AiHarnessInstanceId {
    type Error = AiError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<AiHarnessInstanceId> for String {
    fn from(value: AiHarnessInstanceId) -> Self {
        value.0
    }
}

/// Explicit per-instance consent state governing host-side probing of local
/// harness account and usage state.
///
/// Defaults to [`Self::Unset`], which is fail-closed: hosts and drivers must
/// treat only [`Self::Allowed`] as consent to probe local usage/quota state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiHarnessUsageAccess {
    /// Consent has not yet been recorded (fail-closed).
    #[default]
    Unset,
    /// Host-side local account/usage/quota probing is explicitly permitted.
    Allowed,
    /// Host-side local account/usage/quota probing is explicitly denied.
    Denied,
}

impl AiHarnessUsageAccess {
    /// Returns whether host-side probing of local usage/quota state is allowed.
    pub const fn is_allowed(self) -> bool {
        matches!(self, Self::Allowed)
    }
}

/// Validated URL accepted for browser-based harness authentication flows.
///
/// Permits `https://` URLs with a host and no userinfo, or `http://` URLs
/// strictly targeting loopback callback hosts (`127.0.0.1`, `[::1]`, or
/// `localhost`) with no userinfo. Any other scheme, non-loopback `http://`,
/// userinfo component, control character, or non-absolute URL is refused.
///
/// This type proves URL shape only; hosts remain responsible for outbound
/// network policy and OAuth state/PKCE verification.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AiHarnessAuthUrl(String);

impl AiHarnessAuthUrl {
    /// Parses and validates a browser authentication URL.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for non-absolute URLs, userinfo
    /// components, non-`https` schemes other than loopback `http`, control
    /// characters, or URLs exceeding [`MAX_AI_HARNESS_URL_BYTES`].
    pub fn parse(raw: impl AsRef<str>) -> Result<Self, AiError> {
        let raw = raw.as_ref();
        validate_url_envelope(raw)?;
        let parsed = url::Url::parse(raw)
            .map_err(|_| AiError::InvalidInput("invalid harness auth URL".to_owned()))?;
        if !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.cannot_be_a_base()
            || parsed.host().is_none()
        {
            return Err(AiError::InvalidInput(
                "harness auth URL must be an absolute URL without userinfo".to_owned(),
            ));
        }
        let permitted = match parsed.scheme() {
            "https" => true,
            "http" => is_exact_loopback_callback_host(&parsed),
            _ => false,
        };
        if !permitted {
            return Err(AiError::InvalidInput(
                "harness browser auth URL must use https:// or loopback http://".to_owned(),
            ));
        }
        let normalized: String = parsed.into();
        validate_url_envelope(&normalized)?;
        Ok(Self(normalized))
    }

    /// Returns the validated URL string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for AiHarnessAuthUrl {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for AiHarnessAuthUrl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl TryFrom<String> for AiHarnessAuthUrl {
    type Error = AiError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl From<AiHarnessAuthUrl> for String {
    fn from(value: AiHarnessAuthUrl) -> Self {
        value.0
    }
}

/// Validated `https://`-only URL accepted for remote device-code verification.
///
/// Refuses plain `http://` (even on loopback), non-`https` schemes, userinfo
/// components, control characters, and non-absolute URLs.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AiHarnessHttpsUrl(String);

impl AiHarnessHttpsUrl {
    /// Parses and validates an `https://`-only URL.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] unless the URL is an absolute
    /// `https://` URL with a host, no userinfo, no control characters, and at
    /// most [`MAX_AI_HARNESS_URL_BYTES`] bytes.
    pub fn parse(raw: impl AsRef<str>) -> Result<Self, AiError> {
        let raw = raw.as_ref();
        validate_url_envelope(raw)?;
        let parsed = url::Url::parse(raw)
            .map_err(|_| AiError::InvalidInput("invalid harness https URL".to_owned()))?;
        if parsed.scheme() != "https"
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.cannot_be_a_base()
            || parsed.host().is_none()
        {
            return Err(AiError::InvalidInput(
                "harness device verification URL must be an absolute https:// URL without userinfo"
                    .to_owned(),
            ));
        }
        let normalized: String = parsed.into();
        validate_url_envelope(&normalized)?;
        Ok(Self(normalized))
    }

    /// Returns the validated `https://` URL string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for AiHarnessHttpsUrl {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for AiHarnessHttpsUrl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl TryFrom<String> for AiHarnessHttpsUrl {
    type Error = AiError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl From<AiHarnessHttpsUrl> for String {
    fn from(value: AiHarnessHttpsUrl) -> Self {
        value.0
    }
}

/// Control-plane action evaluated by the host's harness access policy.
///
/// Non-exhaustive: future phases may add distinct control-plane actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AiHarnessControlPlaneAction {
    /// List installed/configured harness instances.
    ReadDiscovery,
    /// Change an instance's [`AiHarnessUsageAccess`] consent state.
    ManageUsageAccess,
    /// Read a harness instance's model and option catalog.
    ReadModelCatalog,
    /// Check version and update advisories for a harness instance.
    ReadUpdateAdvisory,
    /// Execute a reviewed update argv plan for a harness instance (admin only).
    ApplyUpdate,
    /// Read redacted account status and status-only auth-flow state.
    ///
    /// Does **not** authorize viewing live sign-in material (browser auth URLs,
    /// device `user_code`s, credential prompts, or terminal excerpts); those
    /// require [`Self::ManageAccountAuth`].
    ReadAccountStatus,
    /// Start, advance, cancel, sign out of, or view live interactive sign-in
    /// material for a harness authentication flow.
    ManageAccountAuth,
    /// Read lightweight quota/plan-limit snapshots and pooled capacity.
    ReadQuota,
}

/// Host-owned authorization policy for AI harness control-plane operations.
///
/// Implementations must fail closed on unknown actions, unknown scopes, or
/// authorization-dependency errors. Allowing a control-plane action never
/// grants provider execution, data egress, or application-tool authority.
///
/// # Scope-level (`None`) vs. per-instance (`Some`) checks
///
/// - When `instance_id` is `None`, the caller is requesting scope-level
///   permission to invoke a list or aggregate query (`aiHarnesses` with
///   [`AiHarnessControlPlaneAction::ReadDiscovery`], or `aiHarnessQuotas` and
///   `aiHarnessPooledQuota` with [`AiHarnessControlPlaneAction::ReadQuota`]).
///   Returning `false` refuses the query with [`AiError::Forbidden`] before
///   the underlying service is invoked.
/// - Returning `true` for `None` grants only entry to the list query: the
///   GraphQL list resolvers subsequently call `can_access_harness` again with
///   `Some(&instance_id)` for every returned instance and drop any denied rows
///   before validation or quota pooling.
/// - Hosts enforcing per-instance grants should allow `None` only for
///   principals permitted to list within `scope` and enforce the exact
///   per-instance check when `instance_id` is `Some(_)`. Hosts that forbid
///   scope-level listing altogether should return `false` for `None`.
#[async_trait]
pub trait AiHarnessControlPlaneAccessPolicy: Send + Sync {
    /// Returns whether `principal` may perform `action` within `scope`, either
    /// at scope level (`instance_id == None`, gating entry to list and pooled
    /// queries) or for one specific harness instance
    /// (`instance_id == Some(_)`).
    ///
    /// List resolvers (`aiHarnesses`, `aiHarnessQuotas`,
    /// `aiHarnessPooledQuota`) first check `instance_id == None` to authorize
    /// scope-level listing, then check `Some(&instance_id)` for every returned
    /// instance and drop denied rows before validation or pooling.
    async fn can_access_harness(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        instance_id: Option<&AiHarnessInstanceId>,
        action: AiHarnessControlPlaneAction,
    ) -> bool;
}

/// Fail-closed default harness control-plane access policy.
#[derive(Clone, Copy, Debug, Default)]
pub struct DenyAllAiHarnessControlPlaneAccessPolicy;

#[async_trait]
impl AiHarnessControlPlaneAccessPolicy for DenyAllAiHarnessControlPlaneAccessPolicy {
    async fn can_access_harness(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _instance_id: Option<&AiHarnessInstanceId>,
        _action: AiHarnessControlPlaneAction,
    ) -> bool {
        false
    }
}

/// Evaluates [`AiHarnessControlPlaneAccessPolicy`] and maps denial to
/// [`AiError::Forbidden`].
///
/// # Errors
///
/// Returns [`AiError::Forbidden`] whenever the policy returns `false`.
pub async fn authorize_harness_control_plane_action(
    policy: &dyn AiHarnessControlPlaneAccessPolicy,
    principal: &AuthPrincipal,
    scope: &AiScope,
    instance_id: Option<&AiHarnessInstanceId>,
    action: AiHarnessControlPlaneAction,
) -> Result<(), AiError> {
    if policy
        .can_access_harness(principal, scope, instance_id, action)
        .await
    {
        Ok(())
    } else {
        Err(AiError::Forbidden)
    }
}

/// Per-instance single-flight lock registry for harness updates and
/// credential-mutating operations.
///
/// Serializes mutating operations on a given [`AiHarnessInstanceId`] without
/// blocking unrelated instances. Dropping the returned
/// [`AiHarnessInstanceLockGuard`] releases the slot immediately.
#[derive(Debug, Default)]
pub struct AiHarnessInstanceLockRegistry {
    locks: Mutex<BTreeMap<AiHarnessInstanceId, Arc<AsyncMutex<()>>>>,
}

/// Active single-flight lease for one [`AiHarnessInstanceId`].
#[derive(Debug)]
pub struct AiHarnessInstanceLockGuard {
    _guard: OwnedMutexGuard<()>,
}

impl AiHarnessInstanceLockRegistry {
    /// Creates an empty single-flight lock registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Attempts to acquire the exclusive single-flight lock for `instance_id`
    /// without waiting.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Conflict`] if another update or credential-mutating
    /// operation is already in flight for `instance_id`, or
    /// [`AiError::InvalidConfiguration`] if the internal lock table is poisoned.
    pub fn try_acquire(
        &self,
        instance_id: &AiHarnessInstanceId,
    ) -> Result<AiHarnessInstanceLockGuard, AiError> {
        let slot = {
            let mut locks = self.locks.lock().map_err(|_| {
                AiError::InvalidConfiguration("harness lock registry poisoned".to_owned())
            })?;
            // Opportunistically prune idle locks so unbounded churn cannot accumulate.
            locks.retain(|existing, mutex| existing == instance_id || Arc::strong_count(mutex) > 1);
            Arc::clone(
                locks
                    .entry(instance_id.clone())
                    .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
            )
        };
        let guard = slot.try_lock_owned().map_err(|_| AiError::Conflict)?;
        Ok(AiHarnessInstanceLockGuard { _guard: guard })
    }
}

pub(crate) fn validate_driver_kind(value: &str) -> Result<(), AiError> {
    let bytes = value.as_bytes();
    if bytes.is_empty()
        || bytes.len() > MAX_AI_HARNESS_DRIVER_KIND_BYTES
        || !matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9')
        || !bytes
            .iter()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
    {
        return Err(AiError::InvalidInput(
            "invalid AI harness driver kind".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_instance_id(value: &str) -> Result<(), AiError> {
    let bytes = value.as_bytes();
    if bytes.is_empty()
        || bytes.len() > MAX_AI_HARNESS_IDENTIFIER_BYTES
        || !bytes[0].is_ascii_alphanumeric()
        || value.contains("..")
        || !bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b':'))
    {
        return Err(AiError::InvalidInput(
            "invalid AI harness instance id".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn is_control_or_format(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch as u32,
            0x00AD
                | 0x0600..=0x0605
                | 0x061C
                | 0x06DD
                | 0x070F
                | 0x0890..=0x0891
                | 0x08E2
                | 0x180E
                | 0x200B..=0x200F
                | 0x202A..=0x202E
                | 0x2060..=0x2064
                | 0x2066..=0x206F
                | 0xFEFF
                | 0xFFF9..=0xFFFB
                | 0x110BD
                | 0x110CD
                | 0x13430..=0x1343F
                | 0x1BCA0..=0x1BCA3
                | 0x1D173..=0x1D17A
                | 0xE0001
                | 0xE0020..=0xE007F
        )
}

pub(crate) fn validate_identifier(value: &str, field: &str) -> Result<(), AiError> {
    if value.trim().is_empty()
        || value != value.trim()
        || value.len() > MAX_AI_HARNESS_IDENTIFIER_BYTES
        || value.chars().any(is_control_or_format)
    {
        return Err(AiError::InvalidInput(format!("invalid AI harness {field}")));
    }
    Ok(())
}

pub(crate) fn validate_display_text(value: &str, field: &str) -> Result<(), AiError> {
    if value.trim().is_empty()
        || value.len() > MAX_AI_HARNESS_DISPLAY_BYTES
        || value.chars().any(is_control_or_format)
    {
        return Err(AiError::InvalidInput(format!("invalid AI harness {field}")));
    }
    Ok(())
}

pub(crate) fn validate_optional_display_text(
    value: Option<&str>,
    field: &str,
) -> Result<(), AiError> {
    if let Some(value) = value {
        validate_display_text(value, field)?;
    }
    Ok(())
}

pub(crate) fn validate_timestamp(timestamp: i64, field: &str) -> Result<(), AiError> {
    if timestamp < 0 {
        return Err(AiError::InvalidInput(format!("invalid AI harness {field}")));
    }
    Ok(())
}

fn validate_url_envelope(raw: &str) -> Result<(), AiError> {
    if raw.is_empty()
        || raw.len() > MAX_AI_HARNESS_URL_BYTES
        || raw.chars().any(is_control_or_format)
    {
        return Err(AiError::InvalidInput("invalid harness URL".to_owned()));
    }
    Ok(())
}

fn is_exact_loopback_callback_host(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(address)) => address == Ipv4Addr::LOCALHOST,
        Some(url::Host::Ipv6(address)) => address == Ipv6Addr::LOCALHOST,
        Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}
