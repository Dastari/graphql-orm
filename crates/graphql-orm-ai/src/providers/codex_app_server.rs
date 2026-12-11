//! Strict run-scoped Codex app-server process and retained-thread boundary.
//!
//! The default path reuses one bounded process while starting a fresh ephemeral
//! thread per call. A separately planned provider-session path may resume one
//! exact protected thread cursor. Experimental dynamic tools are disabled by
//! default; when a registration explicitly enables them, the adapter admits
//! only exact reviewed definitions and delegates execution back to the
//! ordinary coordinator. Every other server-initiated request remains
//! forbidden.

use super::{
    AiCodexAppServerSupportedVersions, AiCodexAppServerVersionObservation,
    AiCodexAppServerVersionReadiness,
};
use crate::provider::ModelToolOffer;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use agql_auth::Clock;
use async_trait::async_trait;
use base64::Engine as _;
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore, oneshot};

use crate::entity_references::{
    ResolvedWrite, entity_reference_unavailable_marker, is_entity_reference_envelope,
    write_resolved_before,
};
use crate::{
    AiProvider, AiProviderCapabilitySessionBinding, AiProviderDispatchOutcome,
    AiProviderFailureCategory, AiProviderRunBinding, AiProviderRunCloseOutcome,
    AiProviderRunCloseReason, AiProviderRunInterruptOutcome, ModelBuiltinTool,
    ModelContinuationMode, ModelDispatchReferences, ModelInputBlock, ModelReasoningEffort,
    ModelReasoningEffortProfile, ModelReasoningSummaryRequest, ModelRequest, ModelToolDefinition,
    ModelWebSearchDomainPolicy, ProviderCapabilities, ProviderDynamicToolCall,
    ProviderDynamicToolResponder, ProviderError, ProviderEventStream, ProviderKind,
    ProviderRequestContext,
};

const MAXIMUM_PROCESSES: usize = 4_096;
const MAXIMUM_TURNS_PER_RUN: u32 = 1_024;
const MAXIMUM_FRAME_BYTES: usize = 16 * 1024 * 1024;
const MAXIMUM_TEXT_BYTES: usize = 16 * 1024 * 1024;
const MAXIMUM_TEXT_BLOCKS: usize = 256;
const MAXIMUM_BOOTSTRAP_INSTRUCTION_BLOCKS: usize = 16;
const MAXIMUM_BOOTSTRAP_INSTRUCTION_BYTES: usize = 64 * 1024;
const MAXIMUM_IDENTIFIER_BYTES: usize = 200;
const MAXIMUM_VERSION_BYTES: usize = 200;
const MAXIMUM_RUNTIME_WARNING_MESSAGE_BYTES: usize = 4 * 1024;
const MAXIMUM_RUNTIME_WARNING_BYTES_PER_WINDOW: usize = 16 * 1024;
const MAXIMUM_RUNTIME_WARNINGS_PER_WINDOW: usize = 8;
const MAXIMUM_CAPABILITY_SESSION_BINDINGS: usize = 256;
const MAXIMUM_WEB_SEARCH_RESULTS_PER_CALL: usize = 100;
const MAXIMUM_WEB_SEARCH_RESULT_BYTES_PER_CALL: usize = 1024 * 1024;
const MAXIMUM_WEB_SEARCH_FIELD_BYTES: usize = 64 * 1024;
const THREAD_STATE_INDEX_PAGE_SIZE: usize = 100;
const MAXIMUM_THREAD_STATE_INDEX_PAGES: usize = 512;
const MAXIMUM_THREAD_STATE_INDEX_RECORDS: usize =
    THREAD_STATE_INDEX_PAGE_SIZE * MAXIMUM_THREAD_STATE_INDEX_PAGES;
const MAXIMUM_TIMEOUT: Duration = Duration::from_secs(60 * 60);

const ALL_THREAD_SOURCE_KINDS: [&str; 10] = [
    "cli",
    "vscode",
    "exec",
    "appServer",
    "subAgent",
    "subAgentReview",
    "subAgentCompact",
    "subAgentThreadSpawn",
    "subAgentOther",
    "unknown",
];

fn provider_timeout_error() -> ProviderError {
    ProviderError::Classified(AiProviderFailureCategory::Timeout)
}

fn codex_dispatch_outcome(
    result: Result<ProviderEventStream, ProviderError>,
) -> AiProviderDispatchOutcome {
    match result {
        Ok(stream) => AiProviderDispatchOutcome::Dispatched(stream),
        Err(
            error @ (ProviderError::CodexVersionRefused(_)
            | ProviderError::NewlyBoundTurnRejected(_)
            | ProviderError::RetainedTurnRejected(_)),
        ) => AiProviderDispatchOutcome::RejectedBeforeDispatch(error),
        Err(error) => AiProviderDispatchOutcome::FailedAfterPossibleDispatch(error),
    }
}

const OPTED_OUT_NOTIFICATION_METHODS: [&str; 8] = [
    "thread/status/changed",
    // Peer read-marker state, observed mid-turn on persistent threads on 0.165.0
    // and 0.166.0. It carries no turn settlement or execution authority.
    "thread/readState/changed",
    "thread/settings/updated",
    "thread/goal/cleared",
    "mcpServer/startupStatus/updated",
    "account/rateLimits/updated",
    // Account-status broadcasts are not execution authority. Suppression leaves
    // correlated authentication errors and failed turns authoritative.
    "account/updated",
    // Peer moderation classifier output, observed on 0.165.0 and 0.166.0. It is
    // not execution authority: a blocked turn still ends through turn/completed.
    // Suppression also keeps classifier detail out of the host.
    "turn/moderationMetadata",
];
const REMOTE_CONTROL_STATUS_CHANGED: &str = "remoteControl/status/changed";
const RUNTIME_WARNING: &str = "warning";
const DEPRECATION_NOTICE: &str = "deprecationNotice";
const THREAD_TOKEN_USAGE_UPDATED: &str = "thread/tokenUsage/updated";
const CODE_MODE_HOST_FEATURE: &str = "code_mode_host";
/// Largest nested item timing the actor admits, in milliseconds since the Unix
/// epoch. The peer's values are display metadata, so a value outside the range
/// a JSON number can represent exactly is malformed rather than merely late.
const MAXIMUM_ITEM_TIMING_MS: i64 = 9_007_199_254_740_991;

const DYNAMIC_TOOLS_ONLY_DISABLED_FEATURES: &[&str] = &[
    "apps",
    "auth_elicitation",
    "browser_use",
    "browser_use_external",
    "browser_use_full_cdp_access",
    "code_mode",
    "code_mode_host",
    "code_mode_only",
    "computer_use",
    "current_time_reminder",
    "default_mode_request_user_input",
    "deferred_executor",
    "enable_mcp_apps",
    "goals",
    "hooks",
    "image_generation",
    "in_app_browser",
    "multi_agent",
    "plugins",
    "recommended_plugins",
    "remote_plugin",
    "request_permissions_tool",
    "shell_snapshot",
    "shell_tool",
    "skill_mcp_dependency_install",
    "skill_search",
    "standalone_web_search",
    "token_budget",
    "tool_call_mcp_elicitation",
    "tool_suggest",
    "unified_exec",
    "view_image",
    "workspace_dependencies",
];

/// Exact reviewed Codex app-server protocol contract supported by this
/// adapter.
pub const AI_CODEX_APP_SERVER_PROTOCOL_V2: &str = "app-server-v2";

/// Static deployment-owned instructions installed when a retained Codex
/// thread is created.
///
/// This proof is deliberately separate from [`ModelRequest::instructions`].
/// A retained thread accepts no request-local instructions: browser input,
/// route context, secrets, resolver output, and model-authored text therefore
/// cannot be smuggled into the privileged developer-instruction channel. The
/// exact bounded text is fingerprinted into the immutable provider
/// registration and is rechecked at empty-thread creation, first activation,
/// and every resume.
#[derive(Clone, PartialEq, Eq)]
pub struct AiCodexAppServerBootstrapInstructions {
    blocks: Vec<String>,
    fingerprint: String,
}

impl std::fmt::Debug for AiCodexAppServerBootstrapInstructions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiCodexAppServerBootstrapInstructions")
            .field("blocks", &"<protected-static-configuration>")
            .field("block_count", &self.blocks.len())
            .field("fingerprint", &self.fingerprint)
            .finish()
    }
}

impl AiCodexAppServerBootstrapInstructions {
    /// Creates a disabled bootstrap with no developer instructions.
    pub fn disabled() -> Self {
        Self::from_blocks(Vec::new()).expect("an empty static bootstrap is valid")
    }

    /// Creates one bounded bootstrap from compile-time static host text.
    ///
    /// The static lifetime makes the intended trust boundary explicit. Hosts
    /// must keep only reusable deployment policy here; per-user or per-request
    /// data belongs in ordinary model input and application-tool results.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] for an empty block,
    /// control characters other than tab/newline, excessive block count, or
    /// an aggregate size above 64 KiB.
    pub fn from_static(blocks: &'static [&'static str]) -> Result<Self, ProviderError> {
        Self::from_blocks(blocks.iter().map(|value| (*value).to_owned()).collect())
    }

    fn from_blocks(blocks: Vec<String>) -> Result<Self, ProviderError> {
        let total_bytes = blocks.iter().try_fold(0_usize, |total, block| {
            total
                .checked_add(block.len())
                .ok_or(ProviderError::InvalidConfiguration(
                    "Codex bootstrap instructions are too large".to_owned(),
                ))
        })?;
        if blocks.len() > MAXIMUM_BOOTSTRAP_INSTRUCTION_BLOCKS
            || total_bytes > MAXIMUM_BOOTSTRAP_INSTRUCTION_BYTES
            || blocks.iter().any(|block| {
                block.trim().is_empty()
                    || block
                        .chars()
                        .any(|value| value.is_control() && !matches!(value, '\n' | '\t'))
            })
        {
            return Err(ProviderError::InvalidConfiguration(
                "invalid Codex bootstrap instructions".to_owned(),
            ));
        }
        let mut hasher = Sha256::new();
        hasher.update(b"graphql-orm-ai/codex-app-server-bootstrap/v1\0");
        for block in &blocks {
            hasher.update((block.len() as u64).to_be_bytes());
            hasher.update(block.as_bytes());
        }
        Ok(Self {
            blocks,
            fingerprint: hex::encode(hasher.finalize()),
        })
    }

    /// Stable content fingerprint included in the registration identity.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Whether the retained thread has no static developer instructions.
    pub fn is_disabled(&self) -> bool {
        self.blocks.is_empty()
    }

    fn joined(&self) -> Option<String> {
        (!self.blocks.is_empty()).then(|| self.blocks.join("\n\n"))
    }
}

impl Default for AiCodexAppServerBootstrapInstructions {
    fn default() -> Self {
        Self::disabled()
    }
}

/// Tool-delivery mode declared by the reviewed Codex model catalogue.
///
/// The declaration is deployment evidence bound to the exact executable
/// digest and model registration. It is not selected by the model or a
/// request. Codex models declared as Code Mode-only cannot safely advertise
/// direct dynamic tools when the Code Mode host is unavailable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiCodexAppServerModelToolMode {
    /// Ordinary Responses function tools are model-visible directly.
    Direct,
    /// The model prefers Code Mode but may fall back to direct tools.
    CodeMode,
    /// The model exposes tools only through Code Mode.
    CodeModeOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AiCodexAppServerLaunchProfileKind {
    StrictTextOnlyV1,
    ExperimentalDynamicToolsOnlyV1,
}

/// Closed Codex app-server launch and thread-isolation contract.
///
/// The dynamic-tools-only profile fixes the reviewed CLI feature disables,
/// supplies an empty environment list for every dynamic thread/turn, disables
/// ordinary utility tools and hosted search by default in thread
/// configuration, and requires an isolated configuration home. The process factory remains
/// responsible for applying the returned argument vector and operating-system
/// sandbox exactly; it cannot substitute a broader profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiCodexAppServerLaunchProfile {
    kind: AiCodexAppServerLaunchProfileKind,
    web_search: bool,
}

impl AiCodexAppServerLaunchProfile {
    /// Strict protocol profile for tool-free text turns.
    pub const fn strict_text_only_v1() -> Self {
        Self {
            kind: AiCodexAppServerLaunchProfileKind::StrictTextOnlyV1,
            web_search: false,
        }
    }

    /// Creates the experimental dynamic-tools-only profile for a direct-tool
    /// model registration.
    ///
    /// Code Mode and Code Mode-only catalogue declarations are rejected
    /// because disabling the native Code Mode surface makes their direct
    /// dynamic-tool availability unreliable or impossible.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] unless the reviewed
    /// model catalogue declares [`AiCodexAppServerModelToolMode::Direct`].
    pub fn experimental_dynamic_tools_only_v1(
        model_tool_mode: AiCodexAppServerModelToolMode,
    ) -> Result<Self, ProviderError> {
        if model_tool_mode != AiCodexAppServerModelToolMode::Direct {
            return Err(ProviderError::InvalidConfiguration(
                "Codex dynamic-tools-only profile requires a direct-tool model".to_owned(),
            ));
        }
        Ok(Self {
            kind: AiCodexAppServerLaunchProfileKind::ExperimentalDynamicToolsOnlyV1,
            web_search: false,
        })
    }

    /// Enables or disables native provider-hosted web search for this profile.
    ///
    /// Search is disabled by default. Enabling it changes the immutable
    /// registration identity, removes only the `standalone_web_search`
    /// process disable, and permits one request-authorized web-search policy
    /// to be projected into the closed thread configuration. It does not
    /// enable shell, browser control, MCP, files, or another native surface.
    #[must_use]
    pub const fn with_web_search(mut self, enabled: bool) -> Self {
        self.web_search = enabled;
        self
    }

    /// Exact CLI arguments following the reviewed Codex executable path.
    ///
    /// The dynamic profile deliberately disables every native execution,
    /// browser, connector, collaboration, image, plugin, and interactive tool
    /// feature it relies on being absent. Hosted search remains in that list
    /// unless [`Self::with_web_search`] enables its sole exception. Codex 0.148.0 is
    /// the measured exception for the internal `code_mode_host` process gate:
    /// disabling that one gate suppresses direct `dynamicToolCall` delivery,
    /// so it remains available at process launch while Code Mode, Code
    /// Mode-only routing, and the host itself remain false in the closed
    /// per-thread configuration. The factory must also clear the environment,
    /// use a private configuration home containing no project configuration
    /// or MCP servers, use an empty working directory, and apply its reviewed
    /// external sandbox.
    #[must_use]
    pub fn codex_arguments(self) -> Vec<&'static str> {
        let mut arguments = vec!["app-server", "--stdio", "--strict-config"];
        if self.supports_experimental_dynamic_tools() {
            for feature in DYNAMIC_TOOLS_ONLY_DISABLED_FEATURES {
                // Codex 0.148.0 suppresses direct `dynamicToolCall` delivery
                // when this process-level feature gate is disabled. The
                // per-thread configuration below still sets it false beside
                // Code Mode and every model-native tool surface.
                if *feature == CODE_MODE_HOST_FEATURE {
                    continue;
                }
                if *feature == "standalone_web_search" && self.web_search {
                    continue;
                }
                arguments.extend(["--disable", *feature]);
            }
        }
        arguments
    }

    /// Whether this closed profile supports the experimental dynamic-tool
    /// protocol without native execution tools.
    pub const fn supports_experimental_dynamic_tools(self) -> bool {
        matches!(
            self.kind,
            AiCodexAppServerLaunchProfileKind::ExperimentalDynamicToolsOnlyV1
        )
    }

    /// Whether this profile admits request-authorized native web search.
    pub const fn web_search_enabled(self) -> bool {
        self.web_search
    }

    /// Whether the process must use a private configuration home containing
    /// only the minimum provider authentication material.
    pub const fn requires_isolated_configuration_home(self) -> bool {
        true
    }

    fn identity_label(self) -> &'static str {
        match (self.kind, self.web_search) {
            (AiCodexAppServerLaunchProfileKind::StrictTextOnlyV1, false) => "strict-text-only-v1",
            (AiCodexAppServerLaunchProfileKind::StrictTextOnlyV1, true) => {
                "strict-text-only-v1-web-search"
            }
            (AiCodexAppServerLaunchProfileKind::ExperimentalDynamicToolsOnlyV1, false) => {
                "experimental-dynamic-tools-only-v1"
            }
            (AiCodexAppServerLaunchProfileKind::ExperimentalDynamicToolsOnlyV1, true) => {
                "experimental-dynamic-tools-only-v1-web-search"
            }
        }
    }
}

/// Immutable, content-free identity of one reviewed Codex app-server
/// installation and provider profile.
///
/// A process factory must map this value to one fixed executable, argument
/// vector, cleared environment, working directory, and external sandbox. The
/// model and request cannot select any of those values. Construction proves
/// syntactic validity only; it is not executable-integrity or sandbox evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiCodexAppServerRegistration {
    provider_profile_id: String,
    logical_model: String,
    executable_sha256: String,
    executable_version: String,
    supported_versions: Option<AiCodexAppServerSupportedVersions>,
    sandbox_profile: String,
    protocol_version: String,
    launch_profile: AiCodexAppServerLaunchProfile,
    bootstrap_instructions: AiCodexAppServerBootstrapInstructions,
    reasoning_effort_profile: Option<ModelReasoningEffortProfile>,
    guarded_tool_result_source_delivery: bool,
    resolved_entity_reference_delivery: Option<Duration>,
    capability_session_bindings: BTreeMap<String, AiProviderCapabilitySessionBinding>,
    identity: String,
}

impl AiCodexAppServerRegistration {
    /// Creates one immutable deployment registration identity.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] for malformed or
    /// oversized identifiers, versions, or executable digest.
    pub fn new(
        provider_profile_id: impl Into<String>,
        logical_model: impl Into<String>,
        executable_sha256: impl Into<String>,
        executable_version: impl Into<String>,
        sandbox_profile: impl Into<String>,
        protocol_version: impl Into<String>,
    ) -> Result<Self, ProviderError> {
        let provider_profile_id = provider_profile_id.into();
        let logical_model = logical_model.into();
        let executable_sha256 = executable_sha256.into();
        let executable_version = executable_version.into();
        let sandbox_profile = sandbox_profile.into();
        let protocol_version = protocol_version.into();
        if !valid_identifier(&provider_profile_id)
            || !valid_identifier(&logical_model)
            || !crate::valid_sha256(&executable_sha256)
            || !valid_version(&executable_version)
            || !valid_identifier(&sandbox_profile)
            || protocol_version != AI_CODEX_APP_SERVER_PROTOCOL_V2
        {
            return Err(ProviderError::InvalidConfiguration(
                "invalid Codex app-server registration".to_owned(),
            ));
        }
        let launch_profile = AiCodexAppServerLaunchProfile::strict_text_only_v1();
        let bootstrap_instructions = AiCodexAppServerBootstrapInstructions::disabled();
        let mut registration = Self {
            provider_profile_id,
            logical_model,
            executable_sha256,
            executable_version,
            supported_versions: None,
            sandbox_profile,
            protocol_version,
            launch_profile,
            bootstrap_instructions,
            reasoning_effort_profile: None,
            guarded_tool_result_source_delivery: false,
            resolved_entity_reference_delivery: None,
            capability_session_bindings: BTreeMap::new(),
            identity: String::new(),
        };
        registration.refresh_identity();
        Ok(registration)
    }

    /// Enables resolved entity references in the consuming turn write.
    ///
    /// A retained thread keeps data already written until it is deleted. A later
    /// revocation prevents fresh disclosure and does not remove earlier data
    /// from that thread. The bound starts when the executor begins resolution
    /// and limits when the write may start. Expired or oversized data falls
    /// back to markers. This setting does not change registration identity.
    ///
    /// # Errors
    ///
    /// Returns an invalid-configuration error unless the age is positive and
    /// at most [`crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE`].
    pub fn with_resolved_entity_reference_delivery(
        mut self,
        maximum_age: Duration,
    ) -> Result<Self, ProviderError> {
        if maximum_age.is_zero() || maximum_age > crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE {
            return Err(ProviderError::InvalidConfiguration(
                "invalid entity-reference delivery age".to_owned(),
            ));
        }
        self.resolved_entity_reference_delivery = Some(maximum_age);
        Ok(self)
    }

    /// Freshness bound for resolved delivery, which is disabled by default.
    pub const fn resolved_entity_reference_delivery(&self) -> Option<Duration> {
        self.resolved_entity_reference_delivery
    }

    /// Installs an exact compatibility declaration and invalidates capability bindings.
    /// No declaration preserves legacy model admission. This is not authorization.
    #[must_use]
    pub fn with_supported_versions(mut self, versions: AiCodexAppServerSupportedVersions) -> Self {
        self.supported_versions = Some(versions);
        self.refresh_identity();
        self
    }

    /// Optional model-admission policy. Factories may skip optional version observation
    /// when absent; they must leave policy enforcement to the pool for cleanup launches.
    pub fn supported_versions(&self) -> Option<&AiCodexAppServerSupportedVersions> {
        self.supported_versions.as_ref()
    }

    fn version_readiness(
        &self,
        observation: &AiCodexAppServerVersionObservation,
    ) -> AiCodexAppServerVersionReadiness {
        observation.check(
            self.supported_versions.as_ref(),
            self.executable_sha256(),
            self.executable_version(),
        )
    }

    /// Applies one closed reviewed app-server launch profile.
    ///
    /// This changes the immutable registration identity. It only permits the
    /// adapter to forward an exact provider request to a coordinator-owned
    /// responder; it grants no application-tool or resolver authority. A
    /// process factory must separately attest that it implements this exact
    /// profile before the provider advertises custom tools.
    #[must_use]
    pub fn with_launch_profile(mut self, launch_profile: AiCodexAppServerLaunchProfile) -> Self {
        self.launch_profile = launch_profile;
        self.refresh_identity();
        self
    }

    /// Pins the reviewed final protected-source delivery contract into registration identity.
    ///
    /// Enable only when the actual factory preserves and awaits both the SDK input and
    /// responder guards immediately before transport. The factory must independently
    /// attest that contract. This grants no execution, resource, egress or budget authority.
    /// Enabling invalidates existing capability-session bindings; derive them afterward.
    #[must_use]
    pub fn with_guarded_tool_result_source_delivery(mut self) -> Self {
        self.guarded_tool_result_source_delivery = true;
        self.refresh_identity();
        self
    }

    /// Installs immutable static developer instructions for retained threads.
    ///
    /// The instructions become part of the registration identity and cannot
    /// vary by request. Changing them invalidates existing provider-session
    /// bindings so a stale thread cannot inherit a new trust policy.
    #[must_use]
    pub fn with_bootstrap_instructions(
        mut self,
        bootstrap_instructions: AiCodexAppServerBootstrapInstructions,
    ) -> Self {
        self.bootstrap_instructions = bootstrap_instructions;
        self.refresh_identity();
        self
    }

    /// Installs the exact reviewed effort set and default for this
    /// registration's logical model.
    ///
    /// The profile changes both the immutable registration identity and every
    /// effort-bound provider-session fingerprint. It grants no new Codex tool,
    /// filesystem, shell, browser, network, approval, or dynamic-tool
    /// capability.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] unless the profile is
    /// for this registration's exact logical model.
    pub fn with_reasoning_effort_profile(
        mut self,
        profile: ModelReasoningEffortProfile,
    ) -> Result<Self, ProviderError> {
        if profile.model() != self.logical_model {
            return Err(ProviderError::InvalidConfiguration(
                "Codex reasoning-effort profile model mismatch".to_owned(),
            ));
        }
        self.reasoning_effort_profile = Some(profile);
        self.refresh_identity();
        Ok(self)
    }

    /// Admits one exact capability-delivery binding for retained sessions.
    ///
    /// The binding's complete fingerprint may then appear in a durable
    /// provider-session descriptor. Its embedded registration identity must
    /// equal this registration's exact effort-bound executable, sandbox,
    /// launch-profile, bootstrap, and adapter identity. The admission overlay
    /// does not alter that underlying identity because the binding already
    /// incorporates it; changing the identity still invalidates the binding.
    ///
    /// This method accepts the validated binding object, never a bare final
    /// fingerprint. It grants no capability discovery, execution, retention,
    /// egress, budget, or resolver authority.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] unless the registration
    /// supports retained dynamic tools and the binding uses `EagerExact`,
    /// `ProviderDeferred`, or `FixedBroker` with an exact matching model,
    /// reasoning effort, and embedded registration identity. Client-deferred
    /// definitions cannot be frozen into one retained Codex thread.
    pub fn with_capability_session_binding(
        mut self,
        binding: AiProviderCapabilitySessionBinding,
    ) -> Result<Self, ProviderError> {
        let expected_registration_identity =
            self.provider_session_fingerprint(binding.reasoning_effort())?;
        if !self.experimental_dynamic_tools()
            || !matches!(
                binding.delivery_mode(),
                crate::AiCapabilityDeliveryMode::EagerExact
                    | crate::AiCapabilityDeliveryMode::ProviderDeferred
                    | crate::AiCapabilityDeliveryMode::FixedBroker
            )
            || binding.model() != self.logical_model
            || binding.registration_identity() != expected_registration_identity
            || (self.capability_session_bindings.len() >= MAXIMUM_CAPABILITY_SESSION_BINDINGS
                && !self
                    .capability_session_bindings
                    .contains_key(binding.fingerprint()))
        {
            return Err(ProviderError::InvalidConfiguration(
                "invalid Codex capability-session binding".to_owned(),
            ));
        }
        if self
            .capability_session_bindings
            .get(binding.fingerprint())
            .is_some_and(|existing| existing != &binding)
        {
            return Err(ProviderError::InvalidConfiguration(
                "conflicting Codex capability-session binding".to_owned(),
            ));
        }
        self.capability_session_bindings
            .insert(binding.fingerprint().to_owned(), binding);
        Ok(self)
    }

    fn refresh_identity(&mut self) {
        // Every admitted capability binding incorporates the previous raw
        // identity. An identity-bearing builder used afterward must therefore
        // discard those admissions rather than retaining stale fingerprints.
        self.capability_session_bindings.clear();
        self.identity = registration_identity(self);
    }

    /// Exact immutable launch profile included in the registration identity.
    pub const fn launch_profile(&self) -> AiCodexAppServerLaunchProfile {
        self.launch_profile
    }

    /// Exact static bootstrap proof bound to this registration.
    pub fn bootstrap_instructions(&self) -> &AiCodexAppServerBootstrapInstructions {
        &self.bootstrap_instructions
    }

    /// Deployment-owned provider profile identifier.
    pub fn provider_profile_id(&self) -> &str {
        &self.provider_profile_id
    }

    /// Server-selected logical model.
    pub fn logical_model(&self) -> &str {
        &self.logical_model
    }

    /// Reviewed executable image digest.
    pub fn executable_sha256(&self) -> &str {
        &self.executable_sha256
    }

    /// Reviewed executable version.
    pub fn executable_version(&self) -> &str {
        &self.executable_version
    }

    /// Deployment-owned external sandbox profile.
    pub fn sandbox_profile(&self) -> &str {
        &self.sandbox_profile
    }

    /// Reviewed app-server protocol version.
    pub fn protocol_version(&self) -> &str {
        &self.protocol_version
    }

    /// Whether experimental app-server dynamic tools are enabled for this
    /// immutable registration.
    pub const fn experimental_dynamic_tools(&self) -> bool {
        self.launch_profile.supports_experimental_dynamic_tools()
    }

    /// Stable content-free registration identity used to prevent configuration
    /// swaps inside one claimed run.
    pub fn identity(&self) -> &str {
        &self.identity
    }

    /// Exact reviewed reasoning-effort profile, when explicit selections are
    /// enabled for this registration.
    pub fn reasoning_effort_profile(&self) -> Option<&ModelReasoningEffortProfile> {
        self.reasoning_effort_profile.as_ref()
    }

    /// Returns the immutable provider-session fingerprint for one exact effort
    /// selection.
    ///
    /// Codex app-server documents `turn/start.effort` as applying to the
    /// current and subsequent turns. Consequently this adapter treats effort
    /// as registration-frozen for retained sessions. A setting change must
    /// clean up/rebind the cursor using the new fingerprint.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Unsupported`] unless the registration admits
    /// the selected effort for its exact logical model.
    pub fn provider_session_fingerprint(
        &self,
        effort: ModelReasoningEffort,
    ) -> Result<String, ProviderError> {
        self.reasoning_effort_capabilities()
            .validate_reasoning_effort(&self.logical_model, effort)?;
        let mut hasher = Sha256::new();
        hasher.update(b"graphql-orm-ai/codex-provider-session/v1\0");
        hasher.update(self.identity.as_bytes());
        hasher.update(effort.as_str().as_bytes());
        Ok(hex::encode(hasher.finalize()))
    }

    fn admits_provider_session_fingerprint(&self, fingerprint: &str) -> bool {
        self.capability_session_bindings.contains_key(fingerprint)
            || std::iter::once(ModelReasoningEffort::Unspecified)
                .chain(
                    self.reasoning_effort_profile
                        .as_ref()
                        .into_iter()
                        .flat_map(|profile| profile.supported().iter().copied()),
                )
                .any(|effort| {
                    self.provider_session_fingerprint(effort)
                        .is_ok_and(|expected| expected == fingerprint)
                })
    }

    fn admits_provider_session_effort(
        &self,
        fingerprint: &str,
        effort: ModelReasoningEffort,
    ) -> bool {
        self.provider_session_fingerprint(effort)
            .is_ok_and(|expected| expected == fingerprint)
            || self
                .capability_session_bindings
                .get(fingerprint)
                .is_some_and(|binding| binding.reasoning_effort() == effort)
    }

    fn owns_cleanup_namespace(&self, descriptor: &crate::AiProviderSessionDescriptor) -> bool {
        descriptor.provider_kind() == &ProviderKind::LocalHarness
            && descriptor.provider_profile_id() == self.provider_profile_id
    }

    fn reasoning_effort_capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            reasoning_effort_profiles: self.reasoning_effort_profile.iter().cloned().collect(),
            ..ProviderCapabilities::default()
        }
    }
}

/// Exact request-authorized native web-search settings for one app-server turn.
///
/// This value is derived from [`ModelRequest::builtin_tools`] and its shared
/// built-in call ceiling. Consumers cannot use it to authorize search without
/// the ordinary request egress and budget proofs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiCodexAppServerWebSearchTurnConfig {
    domain_policy: ModelWebSearchDomainPolicy,
    maximum_calls: u64,
}

impl AiCodexAppServerWebSearchTurnConfig {
    /// Exact host-authored public-web or allow-domain policy.
    pub const fn domain_policy(&self) -> &ModelWebSearchDomainPolicy {
        &self.domain_policy
    }

    /// Maximum native web-search item lifecycles admitted for the turn.
    pub const fn maximum_calls(&self) -> u64 {
        self.maximum_calls
    }
}

/// Bounded text and optional native-search input for one fresh app-server turn.
///
/// Static tools and SDK-derived retained images are admitted only through their owning
/// coordinator paths. This type accepts no arbitrary image URL/path, shell, environment,
/// browser, MCP, app, credential or generic JSON-RPC field.
#[derive(Clone, PartialEq)]
pub struct AiCodexAppServerTurnInput {
    model: String,
    instructions: Vec<String>,
    retained_bootstrap_fingerprint: Option<String>,
    input: Vec<String>,
    tool_images: Vec<crate::AiResolvedToolImage>,
    source_delivery: Option<Arc<crate::provider_calls::ToolSourceDelivery>>,
    tools: Vec<ModelToolDefinition>,
    web_search: Option<AiCodexAppServerWebSearchTurnConfig>,
    reasoning_effort: ModelReasoningEffort,
    maximum_output_tokens: u64,
    readiness_probe_tool_id: Option<String>,
}

impl std::fmt::Debug for AiCodexAppServerTurnInput {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiCodexAppServerTurnInput")
            .field("model", &self.model)
            .field("instructions", &"<protected>")
            .field("instruction_count", &self.instructions.len())
            .field(
                "retained_bootstrap_fingerprint",
                &self.retained_bootstrap_fingerprint,
            )
            .field("input", &"<protected>")
            .field("input_count", &self.input.len())
            .field("tool_count", &self.tools.len())
            .field("web_search", &self.web_search)
            .field("reasoning_effort", &self.reasoning_effort)
            .field("maximum_output_tokens", &self.maximum_output_tokens)
            .field("readiness_probe", &self.readiness_probe_tool_id.is_some())
            .finish()
    }
}

impl AiCodexAppServerTurnInput {
    /// Creates one bounded text-only fresh turn.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidRequest`] for an invalid model, empty or
    /// oversized input, excessive instructions, NUL data, or a zero output
    /// ceiling.
    pub(crate) fn new(
        model: impl Into<String>,
        instructions: Vec<String>,
        input: Vec<String>,
        reasoning_effort: ModelReasoningEffort,
        maximum_output_tokens: u64,
    ) -> Result<Self, ProviderError> {
        let turn = Self {
            model: model.into(),
            instructions,
            retained_bootstrap_fingerprint: None,
            input,
            tool_images: Vec::new(),
            source_delivery: None,
            tools: Vec::new(),
            web_search: None,
            reasoning_effort,
            maximum_output_tokens,
            readiness_probe_tool_id: None,
        };
        turn.validate()?;
        Ok(turn)
    }

    fn with_tool_result_context(
        mut self,
        context: &ProviderRequestContext,
    ) -> Result<Self, ProviderError> {
        self.tool_images = context.retained_tool_result_images().to_vec();
        {
            self.source_delivery = context.tool_source_delivery_check();
        }
        if !self.tool_images.is_empty()
            && serde_json::to_vec(&self.protocol_input(self.input())?)
                .map_err(|_| ProviderError::ToolSourceUnavailable)?
                .len()
                > MAXIMUM_FRAME_BYTES
        {
            return Err(ProviderError::ToolSourceUnavailable);
        }
        self.validate()?;
        Ok(self)
    }
    /// Revalidates original protected tool/image sources after process-pool queueing and
    /// immediately before actual `turn/start` transport. It never executes the original tool,
    /// renews action evidence or relies on a retained positive grant decision.
    ///
    /// # Errors
    /// Returns a safe error for unavailable/expired/revoked/cancelled historical sources.
    pub async fn authorize_tool_source_delivery(&self) -> Result<(), ProviderError> {
        if let Some(delivery) = &self.source_delivery {
            delivery.authorize().await?;
        }
        Ok(())
    }
    fn protocol_input(&self, text: &[String]) -> Result<Vec<Value>, ProviderError> {
        if self.tool_images.len() > 4 {
            return Err(ProviderError::ToolSourceUnavailable);
        }
        let mut input = text
            .iter()
            .map(|text| json!({"type":"text","text":text}))
            .collect::<Vec<_>>();
        for image in &self.tool_images {
            input.push(json!({"type":"text","text":serde_json::to_string(&json!({"capturedObservation":true,"capturedAtMs":image.reference().captured_at_ms(),"actionExpiresAtMs":image.reference().action_expires_at_ms(),"retainedUntilMs":image.reference().retained_until_ms(),"actionEvidenceRenewed":false,"currentFieldDescribesOriginalCaptureOnly":true})).map_err(|_|ProviderError::ToolSourceUnavailable)?}));
            input.push(json!({"type":"image","url":format!("data:{};base64,{}",image.reference().mime(),base64::engine::general_purpose::STANDARD.encode(image.bytes()))}));
        }
        Ok(input)
    }

    /// Creates one retained dynamic-tool turn for a host-owned readiness
    /// probe.
    ///
    /// The input is bound to the exact bootstrap instructions and complete
    /// dynamic-tool set that the host supplied when it created the empty
    /// retained thread. This constructor adds no provider, process, tool
    /// execution, egress, or application authority; the host remains
    /// responsible for running the probe in its reviewed sandbox and for
    /// returning no application data.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidRequest`] when the model, prompt,
    /// tools, bootstrap binding, reasoning effort, or output ceiling cannot
    /// form a valid retained dynamic-tool turn.
    pub fn retained_dynamic_tool_readiness_probe(
        model: impl Into<String>,
        bootstrap: &AiCodexAppServerBootstrapInstructions,
        prompt: impl Into<String>,
        tools: Vec<ModelToolDefinition>,
        readiness_tool_id: impl Into<String>,
        reasoning_effort: ModelReasoningEffort,
        maximum_output_tokens: u64,
    ) -> Result<Self, ProviderError> {
        if tools.is_empty() {
            return Err(ProviderError::InvalidRequest);
        }
        let readiness_tool_id = readiness_tool_id.into();
        if !tools.iter().any(|tool| tool.tool_id == readiness_tool_id) {
            return Err(ProviderError::InvalidRequest);
        }
        let mut turn = Self::new(
            model,
            bootstrap.blocks.clone(),
            vec![prompt.into()],
            reasoning_effort,
            maximum_output_tokens,
        )?;
        turn.retained_bootstrap_fingerprint = Some(bootstrap.fingerprint().to_owned());
        turn.tools = tools;
        turn.readiness_probe_tool_id = Some(readiness_tool_id);
        turn.validate()?;
        Ok(turn)
    }

    fn validate(&self) -> Result<(), ProviderError> {
        if !valid_identifier(&self.model)
            || self.instructions.len() > 32
            || self.input.is_empty()
            || self.input.len() > MAXIMUM_TEXT_BLOCKS
            || self.tools.len() > 128
            || !self.text_fits(self.input())
            || self.maximum_output_tokens == 0
            || self.maximum_output_tokens > u64::from(u32::MAX)
            || self.web_search.as_ref().is_some_and(|search| {
                search.maximum_calls == 0
                    || !matches!(
                        search.domain_policy,
                        ModelWebSearchDomainPolicy::PublicWeb
                            | ModelWebSearchDomainPolicy::AllowedDomains { .. }
                    )
            })
        {
            return Err(ProviderError::InvalidRequest);
        }
        if let Some(fingerprint) = &self.retained_bootstrap_fingerprint {
            let bootstrap =
                AiCodexAppServerBootstrapInstructions::from_blocks(self.instructions.clone())
                    .map_err(|_| ProviderError::InvalidRequest)?;
            if !crate::valid_sha256(fingerprint) || bootstrap.fingerprint() != fingerprint {
                return Err(ProviderError::InvalidRequest);
            }
        }
        if self
            .readiness_probe_tool_id
            .as_ref()
            .is_some_and(|tool_id| {
                self.retained_bootstrap_fingerprint.is_none()
                    || !self.tools.iter().any(|tool| tool.tool_id == *tool_id)
            })
        {
            return Err(ProviderError::InvalidRequest);
        }
        Ok(())
    }

    fn text_fits(&self, input: &[String]) -> bool {
        self.instructions
            .iter()
            .chain(input)
            .try_fold(0_usize, |total, value| {
                if value.contains('\0') {
                    return None;
                }
                total.checked_add(value.len())
            })
            .is_some_and(|bytes| bytes <= MAXIMUM_TEXT_BYTES)
    }

    /// Exact server-selected model.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Trusted runtime instructions.
    pub fn instructions(&self) -> &[String] {
        &self.instructions
    }

    /// Bounded text input blocks with unavailable markers for entity references.
    pub fn input(&self) -> &[String] {
        &self.input
    }

    /// Exact reviewed application-tool definitions for this turn.
    pub fn tools(&self) -> &[ModelToolDefinition] {
        &self.tools
    }

    /// Request-authorized native web-search configuration, when supplied.
    pub fn web_search(&self) -> Option<&AiCodexAppServerWebSearchTurnConfig> {
        self.web_search.as_ref()
    }

    /// Exact validated reasoning-effort selection for this turn.
    pub const fn reasoning_effort(&self) -> ModelReasoningEffort {
        self.reasoning_effort
    }

    /// Requested output-token ceiling.
    pub const fn maximum_output_tokens(&self) -> u64 {
        self.maximum_output_tokens
    }

    fn try_from_model_request(request: ModelRequest) -> Result<Self, ProviderError> {
        Self::try_from_tool_free_request(request, ModelContinuationMode::StatelessReplay)
    }

    fn try_from_retained_model_request(
        request: ModelRequest,
        bootstrap: &AiCodexAppServerBootstrapInstructions,
    ) -> Result<Self, ProviderError> {
        let request = retained_request_with_bootstrap(request, bootstrap)?;
        let mut input =
            Self::try_from_tool_free_request(request, ModelContinuationMode::ProviderRetained)?;
        input.retained_bootstrap_fingerprint = Some(bootstrap.fingerprint().to_owned());
        input.validate()?;
        Ok(input)
    }

    fn try_from_tool_free_request(
        request: ModelRequest,
        expected_mode: ModelContinuationMode,
    ) -> Result<Self, ProviderError> {
        request.validate()?;
        let web_search = codex_web_search_turn_config(&request)?;
        if request.continuation.is_some()
            || request.continuation_mode != expected_mode
            || !request.tools.is_empty()
            || request.reasoning_summary != ModelReasoningSummaryRequest::Disabled
            || request.output_schema.is_some()
        {
            return Err(ProviderError::Unsupported);
        }
        let input = request
            .input
            .into_iter()
            .map(|block| match block {
                ModelInputBlock::Text { text } => Ok(text),
                ModelInputBlock::Json { value } => entity_reference_unavailable_marker(&value)
                    .map(|marker| marker.to_string())
                    .ok_or(ProviderError::Unsupported),
                ModelInputBlock::ToolResult { .. } | ModelInputBlock::Attachment { .. } => {
                    Err(ProviderError::Unsupported)
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut turn = Self::new(
            request.model,
            request.instructions,
            input,
            request.reasoning_effort,
            request
                .maximum_output_tokens
                .ok_or(ProviderError::InvalidRequest)?,
        )?;
        turn.web_search = web_search;
        turn.validate()?;
        Ok(turn)
    }

    fn try_from_dynamic_request(request: ModelRequest) -> Result<Self, ProviderError> {
        request.validate()?;
        let web_search = codex_web_search_turn_config(&request)?;
        if request.tools.is_empty()
            || (request.continuation.is_some() && request.native_approved_outcome_hash().is_none())
            || request.continuation_mode != ModelContinuationMode::ProviderRetained
            || request.reasoning_summary != ModelReasoningSummaryRequest::Disabled
            || request.output_schema.is_some()
        {
            return Err(ProviderError::Unsupported);
        }
        let input = request
            .input
            .iter()
            .map(|block| match block {
                ModelInputBlock::Text { text } => Ok(text.clone()),
                ModelInputBlock::Json { value } => {
                    let marker = entity_reference_unavailable_marker(value);
                    serde_json::to_string(marker.as_ref().unwrap_or(value))
                        .map_err(|_| ProviderError::InvalidRequest)
                }
                ModelInputBlock::ToolResult { .. } | ModelInputBlock::Attachment { .. } => {
                    Err(ProviderError::Unsupported)
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut turn = Self::new(
            request.model,
            request.instructions,
            input,
            request.reasoning_effort,
            request
                .maximum_output_tokens
                .ok_or(ProviderError::InvalidRequest)?,
        )?;
        turn.tools = request.tools;
        turn.web_search = web_search;
        turn.validate()?;
        Ok(turn)
    }

    fn try_from_retained_dynamic_request(
        request: ModelRequest,
        bootstrap: &AiCodexAppServerBootstrapInstructions,
    ) -> Result<Self, ProviderError> {
        let request = retained_request_with_bootstrap(request, bootstrap)?;
        let mut input = Self::try_from_dynamic_request(request)?;
        input.retained_bootstrap_fingerprint = Some(bootstrap.fingerprint().to_owned());
        input.validate()?;
        Ok(input)
    }

    fn instruction_fingerprint(&self) -> Result<String, ProviderError> {
        Ok(
            AiCodexAppServerBootstrapInstructions::from_blocks(self.instructions.clone())?
                .fingerprint()
                .to_owned(),
        )
    }
}

/// One consuming Codex turn dispatch. It implements neither `Clone` nor `Serialize`.
///
/// The inspectable turn contains only unavailable markers. Resolved data can
/// be delivered only by [`AiCodexAppServerProtocolActor::write_turn`] during
/// the process call that received this dispatch. The value grants no tool,
/// session, or disclosure authority.
pub struct AiCodexAppServerTurnDispatch {
    input: AiCodexAppServerTurnInput,
    resolved: Option<ResolvedTurnInput>,
    scope: Option<TurnWriteScope>,
}

struct ResolvedTurnInput {
    deadline: std::time::Instant,
    replacements: Vec<(usize, String)>,
}

struct TurnWriteScope {
    ended: oneshot::Receiver<()>,
    process: Weak<AiCodexAppServerLaunchedProcess>,
}

impl std::fmt::Debug for AiCodexAppServerTurnDispatch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiCodexAppServerTurnDispatch")
            .field("input", &self.input)
            .finish_non_exhaustive()
    }
}

impl From<AiCodexAppServerTurnInput> for AiCodexAppServerTurnDispatch {
    /// Creates a dispatch from marker-only input, such as a readiness probe.
    fn from(input: AiCodexAppServerTurnInput) -> Self {
        Self {
            input,
            resolved: None,
            scope: None,
        }
    }
}

impl AiCodexAppServerTurnDispatch {
    /// The cloneable turn input for thread preparation and policy checks.
    pub const fn turn_input(&self) -> &AiCodexAppServerTurnInput {
        &self.input
    }

    fn resolve_input(
        registration: &AiCodexAppServerRegistration,
        request: &ModelRequest,
        references: ModelDispatchReferences,
    ) -> Option<ResolvedTurnInput> {
        let deadline =
            references.write_deadline(registration.resolved_entity_reference_delivery()?)?;
        let replacements = request
            .input
            .iter()
            .enumerate()
            .filter_map(|(index, block)| {
                let ModelInputBlock::Json { value } = block else {
                    return None;
                };
                if !is_entity_reference_envelope(value) {
                    return None;
                }
                let wire = references.wire_json(value);
                (wire.get("status").and_then(Value::as_str) == Some("resolved"))
                    .then(|| (index, wire.to_string()))
            })
            .collect::<Vec<_>>();
        (!replacements.is_empty()).then_some(ResolvedTurnInput {
            deadline,
            replacements,
        })
    }
}

fn codex_web_search_turn_config(
    request: &ModelRequest,
) -> Result<Option<AiCodexAppServerWebSearchTurnConfig>, ProviderError> {
    match request.builtin_tools.as_slice() {
        [] => {
            if request.maximum_builtin_tool_calls.is_some() {
                Err(ProviderError::InvalidRequest)
            } else {
                Ok(None)
            }
        }
        [ModelBuiltinTool::WebSearch { domains }] => {
            if matches!(domains, ModelWebSearchDomainPolicy::BlockedDomains { .. }) {
                return Err(ProviderError::Unsupported);
            }
            Ok(Some(AiCodexAppServerWebSearchTurnConfig {
                domain_policy: domains.clone(),
                maximum_calls: request
                    .maximum_builtin_tool_calls
                    .ok_or(ProviderError::InvalidRequest)?,
            }))
        }
        _ => Err(ProviderError::Unsupported),
    }
}

fn retained_request_with_bootstrap(
    mut request: ModelRequest,
    bootstrap: &AiCodexAppServerBootstrapInstructions,
) -> Result<ModelRequest, ProviderError> {
    if request.instructions.is_empty() {
        request.instructions = bootstrap.blocks.clone();
        return Ok(request);
    }
    if request.instructions == bootstrap.blocks {
        return Ok(request);
    }
    Err(ProviderError::Rejected)
}

/// Resource limits for the run-scoped app-server pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiCodexAppServerRunLimits {
    maximum_processes: usize,
    maximum_processes_per_owner: usize,
    maximum_turns_per_run: u32,
    startup_timeout: Duration,
    turn_timeout: Duration,
    interrupt_timeout: Duration,
    shutdown_timeout: Duration,
}

impl AiCodexAppServerRunLimits {
    /// Creates bounded process, turn, and lifecycle limits.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when a count is zero or
    /// above its hard maximum, or a timeout is zero or above one hour.
    pub fn new(
        maximum_processes: usize,
        maximum_turns_per_run: u32,
        startup_timeout: Duration,
        turn_timeout: Duration,
        interrupt_timeout: Duration,
        shutdown_timeout: Duration,
    ) -> Result<Self, ProviderError> {
        if !(1..=MAXIMUM_PROCESSES).contains(&maximum_processes)
            || !(1..=MAXIMUM_TURNS_PER_RUN).contains(&maximum_turns_per_run)
            || [
                startup_timeout,
                turn_timeout,
                interrupt_timeout,
                shutdown_timeout,
            ]
            .into_iter()
            .any(|timeout| timeout.is_zero() || timeout > MAXIMUM_TIMEOUT)
        {
            return Err(ProviderError::InvalidConfiguration(
                "invalid Codex app-server run limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_processes,
            maximum_processes_per_owner: maximum_processes.min(4),
            maximum_turns_per_run,
            startup_timeout,
            turn_timeout,
            interrupt_timeout,
            shutdown_timeout,
        })
    }

    /// Maximum simultaneously retained run processes.
    pub const fn maximum_processes(self) -> usize {
        self.maximum_processes
    }

    /// Sets the maximum simultaneously retained processes for one principal
    /// subject across its runs and sessions.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] unless the value is in
    /// `1..=maximum_processes`.
    pub fn with_maximum_processes_per_owner(
        mut self,
        maximum_processes_per_owner: usize,
    ) -> Result<Self, ProviderError> {
        if !(1..=self.maximum_processes).contains(&maximum_processes_per_owner) {
            return Err(ProviderError::InvalidConfiguration(
                "invalid Codex app-server per-owner limit".to_owned(),
            ));
        }
        self.maximum_processes_per_owner = maximum_processes_per_owner;
        Ok(self)
    }

    /// Maximum simultaneously retained processes for one principal subject.
    pub const fn maximum_processes_per_owner(self) -> usize {
        self.maximum_processes_per_owner
    }

    /// Maximum fresh turns sent through one retained process.
    pub const fn maximum_turns_per_run(self) -> u32 {
        self.maximum_turns_per_run
    }

    /// Maximum process launch and protocol initialization duration.
    pub const fn startup_timeout(self) -> Duration {
        self.startup_timeout
    }

    /// Maximum wall-clock duration of one provider turn stream.
    pub const fn turn_timeout(self) -> Duration {
        self.turn_timeout
    }

    /// Maximum graceful interruption duration.
    pub const fn interrupt_timeout(self) -> Duration {
        self.interrupt_timeout
    }

    /// Maximum graceful shutdown duration before the process drop-kill
    /// fallback remains responsible for cleanup.
    pub const fn shutdown_timeout(self) -> Duration {
        self.shutdown_timeout
    }
}

impl Default for AiCodexAppServerRunLimits {
    fn default() -> Self {
        Self {
            maximum_processes: 32,
            maximum_processes_per_owner: 4,
            maximum_turns_per_run: 16,
            startup_timeout: Duration::from_secs(30),
            turn_timeout: Duration::from_secs(5 * 60),
            interrupt_timeout: Duration::from_secs(5),
            shutdown_timeout: Duration::from_secs(5),
        }
    }
}

/// Strict Codex app-server provider adapter.
///
/// The default registration is tool-free and starts fresh ephemeral threads.
/// An exact provider-session turn may instead resume a protected cursor, and
/// an explicit experimental registration may offer reviewed dynamic tools
/// whose execution remains coordinator-owned. Native web search is a separate
/// default-off built-in. Other provider built-ins, stateless conversation
/// continuations, attachments, structured output, and raw reasoning remain
/// unavailable.
#[derive(Clone, Debug)]
pub struct AiCodexAppServerProvider {
    registration: Arc<AiCodexAppServerRegistration>,
    pool: AiCodexAppServerRunPool,
}

impl AiCodexAppServerProvider {
    /// Creates a provider bound to one immutable registration and process
    /// pool.
    pub fn new(
        registration: Arc<AiCodexAppServerRegistration>,
        pool: AiCodexAppServerRunPool,
    ) -> Self {
        Self { registration, pool }
    }

    /// Exact immutable deployment registration.
    pub fn registration(&self) -> &AiCodexAppServerRegistration {
        &self.registration
    }

    /// Creates the exact retained-thread cleanup adapter using the host's
    /// trusted clock.
    pub fn provider_session_deletion_service(
        &self,
        clock: Arc<dyn Clock>,
    ) -> AiCodexAppServerProviderSessionDeletionService {
        AiCodexAppServerProviderSessionDeletionService {
            registration: self.registration.clone(),
            pool: self.pool.clone(),
            clock,
        }
    }
}

fn validate_registration_web_search(
    registration: &AiCodexAppServerRegistration,
    request: &ModelRequest,
) -> Result<(), ProviderError> {
    let requested = request
        .builtin_tools
        .iter()
        .any(|tool| matches!(tool, ModelBuiltinTool::WebSearch { .. }));
    if requested && !registration.launch_profile().web_search_enabled() {
        return Err(ProviderError::Unsupported);
    }
    Ok(())
}

/// Bounded deletion/absence adapter for retained Codex app-server threads.
#[derive(Clone)]
pub struct AiCodexAppServerProviderSessionDeletionService {
    registration: Arc<AiCodexAppServerRegistration>,
    pool: AiCodexAppServerRunPool,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for AiCodexAppServerProviderSessionDeletionService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiCodexAppServerProviderSessionDeletionService")
            .field("registration", &self.registration.identity())
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl crate::AiProviderSessionDeletionService for AiCodexAppServerProviderSessionDeletionService {
    async fn delete_or_confirm_absent(
        &self,
        request: &crate::AiProviderSessionDeletionRequest,
    ) -> Result<crate::AiProviderSessionAbsenceProof, ProviderError> {
        let descriptor = request.claim().descriptor();
        if !self.registration.owns_cleanup_namespace(descriptor)
            || request.cursor().kind() != "codex.app_server.thread.v2"
        {
            return Err(ProviderError::Rejected);
        }
        self.pool
            .delete_or_confirm_detached_thread_absent(self.registration.clone(), request.cursor())
            .await?;
        Ok(crate::AiProviderSessionAbsenceProof::for_request(
            request,
            self.clock.now(),
        ))
    }
}

#[async_trait]
impl AiProvider for AiCodexAppServerProvider {
    fn provider_kind(&self) -> ProviderKind {
        ProviderKind::LocalHarness
    }

    // Dynamic tools are installed once by `thread/start`; bound `turn/start` requests carry
    // none and are rejected with `FrozenDefinitionMismatch` unless they equal that set.
    fn freezes_session_tool_surface(&self) -> bool {
        self.registration.experimental_dynamic_tools()
    }

    fn supports_tool_result_images(&self) -> bool {
        self.registration.experimental_dynamic_tools()
            && self.registration.guarded_tool_result_source_delivery
            && self.pool.supports_tool_result_source_delivery()
            && self
                .pool
                .supports_launch_profile(self.registration.launch_profile())
    }

    fn supports_tool_result_source_delivery(&self) -> bool {
        self.registration.experimental_dynamic_tools()
            && self.registration.guarded_tool_result_source_delivery
            && self.pool.supports_tool_result_source_delivery()
            && self
                .pool
                .supports_launch_profile(self.registration.launch_profile())
    }

    fn supports_tool_result_image_policy(&self, descriptor: &crate::AiToolDescriptor) -> bool {
        let Some(policy) = &descriptor.result_media else {
            return true;
        };
        let wire = policy
            .limits()
            .maximum_raw_bytes()
            .div_ceil(3)
            .checked_mul(4)
            .and_then(|bytes| bytes.checked_add(descriptor.maximum_result_bytes))
            .and_then(|bytes| {
                bytes.checked_add(u64::from(policy.limits().maximum_images()) * 1024 + 1024)
            });
        self.supports_tool_result_images()
            && wire.is_some_and(|bytes| bytes <= MAXIMUM_FRAME_BYTES as u64)
    }

    fn capabilities(&self) -> ProviderCapabilities {
        let dynamic_tools_available = self.registration.experimental_dynamic_tools()
            && self
                .pool
                .supports_launch_profile(self.registration.launch_profile());
        ProviderCapabilities {
            capability_delivery_modes: if dynamic_tools_available {
                [
                    crate::AiCapabilityDeliveryMode::ProviderDeferred,
                    crate::AiCapabilityDeliveryMode::FixedBroker,
                ]
                .into_iter()
                .collect()
            } else {
                Default::default()
            },
            streaming: true,
            custom_tools: dynamic_tools_available,
            web_search: self.registration.launch_profile().web_search_enabled()
                && self
                    .pool
                    .supports_launch_profile(self.registration.launch_profile()),
            provider_retained_continuation: true,
            image_input: self.supports_tool_result_images(),
            local: true,
            reasoning_effort_profiles: self
                .registration
                .reasoning_effort_profile()
                .cloned()
                .into_iter()
                .collect(),
            ..ProviderCapabilities::default()
        }
    }

    async fn stream(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        let (request, references) = dispatch.into_unavailable_parts();
        self.capabilities()
            .validate_reasoning_effort(&request.model, request.reasoning_effort)?;
        context.validate_request(&ProviderKind::LocalHarness, &request)?;
        context.validate_provider_profile(
            &ProviderKind::LocalHarness,
            &request,
            self.registration.provider_profile_id(),
        )?;
        validate_registration_web_search(&self.registration, &request)?;
        let binding = context.run_binding().ok_or(ProviderError::Rejected)?;
        let retained = context.provider_session().cloned();
        if retained.as_ref().is_some_and(|session| {
            !retained_session_matches_effort(&self.registration, session, request.reasoning_effort)
        }) {
            return Err(ProviderError::Rejected);
        }
        let resolved =
            AiCodexAppServerTurnDispatch::resolve_input(&self.registration, &request, references);
        let input = if retained.is_some() {
            AiCodexAppServerTurnInput::try_from_retained_model_request(
                request,
                self.registration.bootstrap_instructions(),
            )?
        } else {
            AiCodexAppServerTurnInput::try_from_model_request(request)?
        }
        .with_tool_result_context(&context)?;
        context.authorize_tool_source_delivery().await?;
        let input = AiCodexAppServerTurnDispatch {
            input,
            resolved,
            scope: None,
        };
        if let Some(session) = retained {
            match session.activation() {
                crate::AiProviderSessionActivation::NewlyBoundEmpty => {
                    self.pool
                        .start_bound_turn(binding, self.registration.clone(), session, input)
                        .await
                }
                crate::AiProviderSessionActivation::ExistingRetained => {
                    self.pool
                        .start_retained_turn(binding, self.registration.clone(), session, input)
                        .await
                }
            }
        } else {
            self.pool
                .start_fresh_turn(binding, self.registration.clone(), input)
                .await
        }
    }

    async fn dispatch(
        &self,
        request: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> AiProviderDispatchOutcome {
        if let Err(error) = self.prepare_dispatch(request.request(), &context).await {
            return AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
        }
        codex_dispatch_outcome(self.stream(request, context).await)
    }

    async fn stream_with_dynamic_tools(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        let (request, references) = dispatch.into_unavailable_parts();
        if !self.registration.experimental_dynamic_tools()
            || !self
                .pool
                .supports_launch_profile(self.registration.launch_profile())
        {
            return Err(ProviderError::Unsupported);
        }
        self.capabilities()
            .validate_reasoning_effort(&request.model, request.reasoning_effort)?;
        context.validate_request(&ProviderKind::LocalHarness, &request)?;
        context.validate_provider_profile(
            &ProviderKind::LocalHarness,
            &request,
            self.registration.provider_profile_id(),
        )?;
        validate_registration_web_search(&self.registration, &request)?;
        let binding = context.run_binding().ok_or(ProviderError::Rejected)?;
        let retained = context.provider_session().cloned();
        if request.native_approved_outcome_hash().is_some()
            && retained.as_ref().is_none_or(|session| {
                session.activation() != crate::AiProviderSessionActivation::ExistingRetained
            })
        {
            return Err(ProviderError::Rejected);
        }

        if retained.as_ref().is_some_and(|session| {
            !retained_session_matches_effort(&self.registration, session, request.reasoning_effort)
        }) {
            return Err(ProviderError::Rejected);
        }
        let resolved =
            AiCodexAppServerTurnDispatch::resolve_input(&self.registration, &request, references);
        let input = if retained.is_some() {
            AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
                request,
                self.registration.bootstrap_instructions(),
            )?
        } else {
            AiCodexAppServerTurnInput::try_from_dynamic_request(request)?
        }
        .with_tool_result_context(&context)?;
        context.authorize_tool_source_delivery().await?;
        let input = AiCodexAppServerTurnDispatch {
            input,
            resolved,
            scope: None,
        };
        if let Some(session) = retained {
            match session.activation() {
                crate::AiProviderSessionActivation::NewlyBoundEmpty => {
                    self.pool
                        .start_bound_dynamic_turn(
                            binding,
                            self.registration.clone(),
                            session,
                            input,
                            responder,
                        )
                        .await
                }
                crate::AiProviderSessionActivation::ExistingRetained => {
                    self.pool
                        .start_retained_dynamic_turn(
                            binding,
                            self.registration.clone(),
                            session,
                            input,
                            responder,
                        )
                        .await
                }
            }
        } else {
            self.pool
                .start_dynamic_turn(binding, self.registration.clone(), input, responder)
                .await
        }
    }

    async fn dispatch_with_dynamic_tools(
        &self,
        request: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> AiProviderDispatchOutcome {
        if let Err(error) = self.prepare_dispatch(request.request(), &context).await {
            return AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
        }
        codex_dispatch_outcome(
            self.stream_with_dynamic_tools(request, context, responder)
                .await,
        )
    }

    async fn interrupt_run(
        &self,
        binding: &AiProviderRunBinding,
    ) -> Result<AiProviderRunInterruptOutcome, ProviderError> {
        self.pool.interrupt_run(binding).await
    }

    async fn close_run(
        &self,
        binding: &AiProviderRunBinding,
        reason: AiProviderRunCloseReason,
    ) -> Result<AiProviderRunCloseOutcome, ProviderError> {
        self.pool.close_run(binding, reason).await
    }

    async fn create_empty_session(
        &self,
        binding: &AiProviderRunBinding,
        descriptor: &crate::AiProviderSessionDescriptor,
        request: &ModelRequest,
    ) -> Result<crate::AiProviderSessionCursor, ProviderError> {
        self.capabilities()
            .validate_reasoning_effort(&request.model, request.reasoning_effort)?;
        validate_registration_web_search(&self.registration, request)?;
        if descriptor.provider_kind() != &ProviderKind::LocalHarness
            || descriptor.provider_profile_id() != self.registration.provider_profile_id()
            || descriptor.provider_model() != self.registration.logical_model()
            || !self.registration.admits_provider_session_effort(
                descriptor.registration_fingerprint(),
                request.reasoning_effort,
            )
            || descriptor.protocol_version() != self.registration.protocol_version()
        {
            return Err(ProviderError::Rejected);
        }
        let input = if request.tools.is_empty() {
            AiCodexAppServerTurnInput::try_from_retained_model_request(
                request.clone(),
                self.registration.bootstrap_instructions(),
            )?
        } else {
            if !self.registration.experimental_dynamic_tools()
                || !self
                    .pool
                    .supports_launch_profile(self.registration.launch_profile())
            {
                return Err(ProviderError::Unsupported);
            }
            AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
                request.clone(),
                self.registration.bootstrap_instructions(),
            )?
        };
        self.pool
            .create_empty_thread(
                *binding,
                self.registration.clone(),
                input.reasoning_effort(),
                input.tools().to_vec(),
                input.web_search().cloned(),
            )
            .await
    }

    async fn discard_empty_session(
        &self,
        binding: &AiProviderRunBinding,
        descriptor: &crate::AiProviderSessionDescriptor,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        if descriptor.provider_kind() != &ProviderKind::LocalHarness
            || descriptor.provider_profile_id() != self.registration.provider_profile_id()
            || descriptor.provider_model() != self.registration.logical_model()
            || !self
                .registration
                .admits_provider_session_fingerprint(descriptor.registration_fingerprint())
            || descriptor.protocol_version() != self.registration.protocol_version()
        {
            return Err(ProviderError::Rejected);
        }
        self.pool.discard_empty_thread(*binding, cursor).await
    }
}

/// One launched app-server process owned by an exact run binding.
///
/// Implementations must expose only the reviewed typed operations below. They
/// must not expose a generic JSON-RPC method, must reject forbidden or unknown
/// inbound traffic, and must be wrapped in
/// [`AiCodexAppServerLaunchedProcess`] with an exact process-tree kill action.
#[async_trait]
pub trait AiCodexAppServerRunProcess: Send + Sync {
    /// Creates one durable empty provider thread and returns its opaque cursor.
    ///
    /// Only the immutable registration-bound bootstrap and reviewed dynamic
    /// tool definitions may enter the thread before the caller durably binds
    /// it. No user input, request-local instruction, route context, secret, or
    /// resolver output is permitted. App-server cannot add dynamic tools
    /// during `thread/resume`; implementations must transmit exactly the
    /// supplied bootstrap and definitions or reject them.
    async fn create_empty_thread(
        &self,
        _model: &str,
        _reasoning_effort: ModelReasoningEffort,
        _bootstrap: &AiCodexAppServerBootstrapInstructions,
        _dynamic_tools: Vec<ModelToolDefinition>,
    ) -> Result<crate::AiProviderSessionCursor, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    /// Creates one durable empty provider thread with optional native search.
    ///
    /// The default preserves disabled-search consumers by delegating `None`
    /// to [`Self::create_empty_thread`]. Implementations must override this
    /// method before accepting an enabled search configuration.
    async fn create_empty_thread_with_web_search(
        &self,
        model: &str,
        reasoning_effort: ModelReasoningEffort,
        bootstrap: &AiCodexAppServerBootstrapInstructions,
        dynamic_tools: Vec<ModelToolDefinition>,
        web_search: Option<AiCodexAppServerWebSearchTurnConfig>,
    ) -> Result<crate::AiProviderSessionCursor, ProviderError> {
        if web_search.is_some() {
            return Err(ProviderError::Unsupported);
        }
        self.create_empty_thread(model, reasoning_effort, bootstrap, dynamic_tools)
            .await
    }

    /// Starts one fresh, text-only thread/turn on the retained process.
    ///
    /// All six turn methods must await
    /// [`AiCodexAppServerProtocolActor::write_turn`] inline to deliver the
    /// dispatch, once the actor has admitted the thread lifecycle. Use the
    /// same [`AiCodexAppServerWriter`] for every outbound frame on that
    /// process. A cancelled or failed write must discard bytes buffered by
    /// the transport. A process must never log raw protocol traffic.
    ///
    /// The implementation must enforce the supplied output-token ceiling or
    /// reject the request before starting it. It must normalize only visible
    /// assistant text and authoritative usage/completion events, and abort the
    /// process on every forbidden or unknown protocol event, except an explicitly
    /// opted-in `IgnoredNotification` from the reviewed actor policy. That result
    /// must emit no event and cannot reset liveness or extend a deadline.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error for protocol, transport, resource, usage,
    /// or normalized-event failure.
    async fn start_fresh_turn(
        &self,
        dispatch: AiCodexAppServerTurnDispatch,
    ) -> Result<ProviderEventStream, ProviderError>;

    /// Starts one fresh thread/turn with experimental native dynamic tools.
    ///
    /// The process must advertise only `dispatch.turn_input().tools()`, forward each exact
    /// `item/tool/call` request to `responder`, and write only the returned
    /// response to app-server. It must not execute, route, or discover tools
    /// itself. Implementations that have not reviewed this protocol remain
    /// fail-closed.
    async fn start_dynamic_turn(
        &self,
        _dispatch: AiCodexAppServerTurnDispatch,
        _responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    /// Starts the first text-only turn directly on the exact empty thread
    /// created and durably bound for this run.
    ///
    /// Implementations must not issue `thread/resume`. The supplied opened
    /// session is crate-fenced to the same run and cursor, and the process
    /// pool admits this operation only once on the exact process that created
    /// the empty thread.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error when the exact loaded thread, cursor,
    /// frozen configuration, or turn cannot be honored.
    async fn start_bound_turn(
        &self,
        _session: crate::AiOpenedProviderSession,
        _dispatch: AiCodexAppServerTurnDispatch,
    ) -> Result<ProviderEventStream, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    /// Starts the first experimental dynamic-tool turn directly on the exact
    /// empty thread created and durably bound for this run.
    ///
    /// Implementations must not issue `thread/resume` and must preserve the
    /// exact frozen tool definitions installed during empty-thread creation.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error when the exact loaded thread, cursor,
    /// frozen tool definitions, responder, or turn cannot be honored.
    async fn start_bound_dynamic_turn(
        &self,
        _session: crate::AiOpenedProviderSession,
        _dispatch: AiCodexAppServerTurnDispatch,
        _responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    /// Resumes one exact opened provider-session cursor and starts a text-only
    /// turn on it.
    async fn start_retained_turn(
        &self,
        _session: crate::AiOpenedProviderSession,
        _dispatch: AiCodexAppServerTurnDispatch,
    ) -> Result<ProviderEventStream, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    /// Resumes one exact opened provider-session cursor and starts an
    /// experimental dynamic-tool turn on it.
    async fn start_retained_dynamic_turn(
        &self,
        _session: crate::AiOpenedProviderSession,
        _dispatch: AiCodexAppServerTurnDispatch,
        _responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    /// Deletes or authoritatively confirms absence of one exact provider
    /// thread cursor.
    async fn delete_thread(
        &self,
        _cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }

    /// Authoritatively confirms that one exact provider thread cursor is
    /// absent from the complete provider state index.
    ///
    /// Implementations must use
    /// [`AiCodexAppServerProtocolActor::begin_thread_absence_confirmation`]
    /// and drive only its content-free continuation outcomes to completion.
    /// They must never log, retain, or expose raw thread-list frames or any
    /// provider-authored thread metadata. The default remains fail-closed for
    /// hosts that have not implemented the reviewed state-index protocol.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error unless the actor exhausts both active and
    /// archived state-index partitions without observing the exact cursor.
    async fn confirm_thread_absent(
        &self,
        _cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }

    /// Interrupts the exact active turn.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error when interruption cannot be requested or
    /// confirmed within the process boundary.
    async fn interrupt(&self) -> Result<(), ProviderError>;

    /// Attempts bounded graceful shutdown of the complete process tree.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error when shutdown cannot be confirmed. Drop
    /// of the crate-owned launched-process wrapper still synchronously invokes
    /// forced process-tree termination.
    async fn shutdown(&self, reason: AiProviderRunCloseReason) -> Result<(), ProviderError>;
}

/// Crate-owned launched-process handle with mandatory synchronous drop-kill.
///
/// The callback must own an exact operating-system process-tree handle rather
/// than an unresolved PID and must be idempotent after graceful shutdown. The
/// wrapper invokes it on every final drop, including unwind, task abortion,
/// stream abandonment, startup failure, and shutdown timeout.
pub struct AiCodexAppServerLaunchedProcess {
    process: Arc<dyn AiCodexAppServerRunProcess>,
    kill_on_drop: Arc<dyn Fn() + Send + Sync>,
    kill_requested: AtomicBool,
    version_observation: AiCodexAppServerVersionObservation,
}

impl std::fmt::Debug for AiCodexAppServerLaunchedProcess {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiCodexAppServerLaunchedProcess")
            .field("process", &"<sandboxed-process-tree>")
            .finish_non_exhaustive()
    }
}

impl AiCodexAppServerLaunchedProcess {
    /// Wraps one process actor and its mandatory synchronous tree-kill action.
    ///
    /// The factory remains responsible for constructing the callback from an
    /// exact race-safe child/process-group/job-object handle and for proving
    /// that invoking it cannot target a replacement process.
    pub fn new(
        process: Arc<dyn AiCodexAppServerRunProcess>,
        kill_on_drop: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self {
            process,
            kill_on_drop,
            kill_requested: AtomicBool::new(false),
            version_observation: AiCodexAppServerVersionObservation::missing(),
        }
    }

    /// Attests fresh version evidence bound to this exact launched executable image.
    /// The trusted factory must preserve the immutable verified image through probing
    /// and execution; an observation of a replaceable path is insufficient.
    #[must_use]
    pub fn with_version_observation(
        mut self,
        observation: AiCodexAppServerVersionObservation,
    ) -> Self {
        self.version_observation = observation;
        self
    }

    fn force_kill(&self) {
        if self
            .kill_requested
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                (self.kill_on_drop)();
            }));
        }
    }

    fn ensure_running(&self) -> Result<(), ProviderError> {
        if self.kill_requested.load(Ordering::Acquire) {
            return Err(ProviderError::Unavailable);
        }
        Ok(())
    }

    async fn create_empty_thread(
        &self,
        model: &str,
        reasoning_effort: ModelReasoningEffort,
        bootstrap: &AiCodexAppServerBootstrapInstructions,
        dynamic_tools: Vec<ModelToolDefinition>,
        web_search: Option<AiCodexAppServerWebSearchTurnConfig>,
    ) -> Result<crate::AiProviderSessionCursor, ProviderError> {
        self.ensure_running()?;
        self.process
            .create_empty_thread_with_web_search(
                model,
                reasoning_effort,
                bootstrap,
                dynamic_tools,
                web_search,
            )
            .await
    }

    async fn with_turn_dispatch<F>(
        self: &Arc<Self>,
        mut dispatch: AiCodexAppServerTurnDispatch,
        start: impl FnOnce(AiCodexAppServerTurnDispatch) -> F,
    ) -> Result<ProviderEventStream, ProviderError>
    where
        F: Future<Output = Result<ProviderEventStream, ProviderError>>,
    {
        self.ensure_running()?;
        let (active, ended) = oneshot::channel();
        dispatch.scope = Some(TurnWriteScope {
            ended,
            process: Arc::downgrade(self),
        });
        let result = start(dispatch).await;
        drop(active);
        result
    }

    async fn start_fresh_turn(
        self: &Arc<Self>,
        dispatch: AiCodexAppServerTurnDispatch,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.with_turn_dispatch(dispatch, |dispatch| self.process.start_fresh_turn(dispatch))
            .await
    }

    async fn start_dynamic_turn(
        self: &Arc<Self>,
        dispatch: AiCodexAppServerTurnDispatch,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.with_turn_dispatch(dispatch, |dispatch| {
            self.process.start_dynamic_turn(dispatch, responder)
        })
        .await
    }

    async fn start_bound_turn(
        self: &Arc<Self>,
        session: crate::AiOpenedProviderSession,
        dispatch: AiCodexAppServerTurnDispatch,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.with_turn_dispatch(dispatch, |dispatch| {
            self.process.start_bound_turn(session, dispatch)
        })
        .await
    }

    async fn start_bound_dynamic_turn(
        self: &Arc<Self>,
        session: crate::AiOpenedProviderSession,
        dispatch: AiCodexAppServerTurnDispatch,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.with_turn_dispatch(dispatch, |dispatch| {
            self.process
                .start_bound_dynamic_turn(session, dispatch, responder)
        })
        .await
    }

    async fn start_retained_turn(
        self: &Arc<Self>,
        session: crate::AiOpenedProviderSession,
        dispatch: AiCodexAppServerTurnDispatch,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.with_turn_dispatch(dispatch, |dispatch| {
            self.process.start_retained_turn(session, dispatch)
        })
        .await
    }

    async fn start_retained_dynamic_turn(
        self: &Arc<Self>,
        session: crate::AiOpenedProviderSession,
        dispatch: AiCodexAppServerTurnDispatch,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.with_turn_dispatch(dispatch, |dispatch| {
            self.process
                .start_retained_dynamic_turn(session, dispatch, responder)
        })
        .await
    }

    async fn delete_thread(
        &self,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        self.ensure_running()?;
        self.process.delete_thread(cursor).await
    }

    async fn confirm_thread_absent(
        &self,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        self.ensure_running()?;
        self.process.confirm_thread_absent(cursor).await
    }

    async fn interrupt(&self) -> Result<(), ProviderError> {
        self.ensure_running()?;
        self.process.interrupt().await
    }

    async fn shutdown(&self, reason: AiProviderRunCloseReason) -> Result<(), ProviderError> {
        if self.kill_requested.load(Ordering::Acquire) {
            return Ok(());
        }
        self.process.shutdown(reason).await
    }
}

impl Drop for AiCodexAppServerLaunchedProcess {
    fn drop(&mut self) {
        self.force_kill();
    }
}

/// Trusted deployment seam that launches one reviewed app-server process.
#[async_trait]
pub trait AiCodexAppServerRunProcessFactory: Send + Sync {
    /// Observes the factory-owned verified image without credentials or a model turn.
    /// Follow the isolation, bounds and immutable-image contract on
    /// [`AiCodexAppServerVersionObservation`]. Cancellation must kill the probe tree.
    /// Advisory only: launch must independently attach fresh evidence to its wrapper.
    /// Legacy factories remain compatible until a version declaration is installed.
    async fn observe_version(
        &self,
        _registration: &AiCodexAppServerRegistration,
    ) -> AiCodexAppServerVersionObservation {
        AiCodexAppServerVersionObservation::missing()
    }

    /// Whether the actual launched process preserves the SDK's protected source guards
    /// through every queue and awaits both input and responder delivery authorization
    /// immediately before transport. Legacy dynamic-tool launch support proves neither.
    /// The compatibility default refuses protected-source/typed-image effects.
    fn supports_tool_result_source_delivery(&self) -> bool {
        false
    }
    /// Whether this factory implements one exact closed launch profile.
    ///
    /// The default keeps existing text-only factories compatible and refuses
    /// the experimental dynamic-tools-only profile. A factory may return true
    /// for that profile only when it uses [`AiCodexAppServerLaunchProfile::codex_arguments`]
    /// unchanged and enforces the documented isolated-home, environment,
    /// working-directory, integrity, and process-sandbox requirements.
    fn supports_launch_profile(&self, profile: AiCodexAppServerLaunchProfile) -> bool {
        profile == AiCodexAppServerLaunchProfile::strict_text_only_v1()
    }

    /// Launches and initializes the exact reviewed registration.
    ///
    /// Initialization must not create or resume threads, start model turns, spend
    /// model budget, or forward business content. The pool owns those operations
    /// after admission; maintenance launches receive only strict cleanup operations.
    ///
    /// Return fresh version attestation rather than enforcing the supported-version
    /// declaration here: the pool distinguishes model admission from maintenance
    /// deletion. All existing image integrity and sandbox requirements still apply.
    /// Keep a tree-kill guard during initialization so cancellation also cleans up.
    ///
    /// The factory must directly execute the verified image without a shell,
    /// clear inherited environment and credentials, apply the fixed external
    /// sandbox, deny unreviewed filesystem/network/child-process authority, and
    /// arrange complete process-tree kill on drop.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error when launch, integrity verification,
    /// sandboxing, or strict protocol initialization fails.
    async fn launch(
        &self,
        registration: Arc<AiCodexAppServerRegistration>,
    ) -> Result<AiCodexAppServerLaunchedProcess, ProviderError>;
}

/// Bounded process pool retaining at most one app-server process per exact
/// claimed-run binding.
///
/// Processes are never shared across bindings. A run freezes its registration
/// identity on first use, rejects concurrent turns, and requires explicit
/// close at every coordinator terminal boundary. This pool contains no
/// durable resume cursor and never resumes a provider thread after restart.
#[derive(Clone)]
pub struct AiCodexAppServerRunPool {
    inner: Arc<RunPoolInner>,
}

impl std::fmt::Debug for AiCodexAppServerRunPool {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiCodexAppServerRunPool")
            .field("limits", &self.inner.limits)
            .finish_non_exhaustive()
    }
}

struct RunPoolInner {
    factory: Arc<dyn AiCodexAppServerRunProcessFactory>,
    limits: AiCodexAppServerRunLimits,
    admission: Arc<Semaphore>,
    registration_identities: Mutex<BTreeMap<AiProviderRunBinding, String>>,
    entries: Mutex<BTreeMap<AiProviderRunBinding, Arc<RunEntry>>>,
}

struct RunEntry {
    registration_identity: String,
    process: Arc<AiCodexAppServerLaunchedProcess>,
    _admission: OwnedSemaphorePermit,
    turn_count: AtomicU32,
    turn_active: AtomicBool,
    poisoned: AtomicBool,
    /// Dynamic tool calls currently executing through the coordinator-owned
    /// responder for this exact run process.
    dynamic_tool_calls_in_flight: AtomicU64,
    /// Closes the race between beginning interruption and checking the
    /// in-flight counter after the provider acknowledgement.
    interrupt_started: AtomicBool,
    /// Remembers a tool call dispatched after interruption began. Once set it
    /// is never cleared: that ordering is outside the measured settlement
    /// evidence even if the responder finishes before the acknowledgement.
    dynamic_tool_call_after_interrupt: AtomicBool,
    empty_thread: Mutex<EmptyThreadActivation>,
}

impl RunEntry {
    fn is_poisoned(&self) -> bool {
        self.poisoned.load(Ordering::Acquire) || self.process.kill_requested.load(Ordering::Acquire)
    }
}

/// Counts coordinator-owned dynamic tool calls for one exact run process.
///
/// The wrapper adds no authority: it forwards the exact call to the
/// coordinator responder and returns its exact result. It exists only so the
/// adapter can prove, at interrupt time, that the interrupted turn has no
/// unresolved dynamic tool call and did not dispatch one after interruption
/// began.
struct DynamicToolCallCounter {
    entry: Arc<RunEntry>,
    inner: Arc<dyn ProviderDynamicToolResponder>,
}

/// Decrements the in-flight counter even when the responder future is dropped
/// by interruption or task cancellation.
struct DynamicToolCallInFlightGuard {
    entry: Arc<RunEntry>,
}

impl Drop for DynamicToolCallInFlightGuard {
    fn drop(&mut self) {
        self.entry
            .dynamic_tool_calls_in_flight
            .fetch_sub(1, Ordering::SeqCst);
    }
}

impl DynamicToolCallCounter {
    fn wrap(
        entry: &Arc<RunEntry>,
        inner: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Arc<dyn ProviderDynamicToolResponder> {
        Arc::new(Self {
            entry: entry.clone(),
            inner,
        })
    }
}

#[async_trait]
impl ProviderDynamicToolResponder for DynamicToolCallCounter {
    async fn respond(
        &self,
        call: ProviderDynamicToolCall,
    ) -> Result<crate::ProviderDynamicToolResult, ProviderError> {
        self.entry
            .dynamic_tool_calls_in_flight
            .fetch_add(1, Ordering::SeqCst);
        let _in_flight = DynamicToolCallInFlightGuard {
            entry: self.entry.clone(),
        };
        if self.entry.interrupt_started.load(Ordering::SeqCst) {
            self.entry
                .dynamic_tool_call_after_interrupt
                .store(true, Ordering::SeqCst);
        }
        self.inner.respond(call).await
    }

    async fn authorize_delivery(
        &self,
        result: &crate::ProviderDynamicToolResult,
    ) -> Result<(), ProviderError> {
        if self.entry.interrupt_started.load(Ordering::SeqCst) {
            return Err(ProviderError::Cancelled);
        }
        self.inner.authorize_delivery(result).await
    }

    async fn reject_invalid_arguments(
        &self,
        call: crate::ProviderInvalidDynamicToolCall,
    ) -> Result<crate::ProviderDynamicToolResult, ProviderError> {
        self.entry
            .dynamic_tool_calls_in_flight
            .fetch_add(1, Ordering::SeqCst);
        let _in_flight = DynamicToolCallInFlightGuard {
            entry: self.entry.clone(),
        };
        if self.entry.interrupt_started.load(Ordering::SeqCst) {
            self.entry
                .dynamic_tool_call_after_interrupt
                .store(true, Ordering::SeqCst);
        }
        self.inner.reject_invalid_arguments(call).await
    }
}

enum EmptyThreadActivation {
    Vacant,
    Creating,
    Available {
        cursor_fingerprint: String,
        bootstrap_fingerprint: String,
        reasoning_effort: ModelReasoningEffort,
        dynamic_tools: Vec<ModelToolDefinition>,
        web_search: Option<AiCodexAppServerWebSearchTurnConfig>,
    },
    Consumed,
}

fn bound_turn_rejected(reason: crate::AiCodexBoundTurnRejection) -> ProviderError {
    ProviderError::NewlyBoundTurnRejected(reason)
}

fn opened_session_matches(
    binding: AiProviderRunBinding,
    registration: &AiCodexAppServerRegistration,
    session: &crate::AiOpenedProviderSession,
) -> bool {
    session.claim().session_id() == binding.session_id()
        && session.claim().run_id() == binding.run_id()
        && session.claim().attempt_id() == binding.attempt_id()
        && session.claim().run_lease_generation() == binding.lease_generation()
        && session.claim().descriptor().provider_profile_id() == registration.provider_profile_id()
        && session.claim().descriptor().provider_model() == registration.logical_model()
        && registration.admits_provider_session_fingerprint(
            session.claim().descriptor().registration_fingerprint(),
        )
        && session.claim().descriptor().protocol_version() == registration.protocol_version()
        && binding.matches_principal_reference(&session.claim().principal_reference)
}

fn retained_session_matches_effort(
    registration: &AiCodexAppServerRegistration,
    session: &crate::AiOpenedProviderSession,
    effort: ModelReasoningEffort,
) -> bool {
    registration.admits_provider_session_effort(
        session.claim().descriptor().registration_fingerprint(),
        effort,
    )
}

struct ActiveTurnGuard {
    entry: Arc<RunEntry>,
    completed: bool,
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        if !self.completed {
            self.entry.poisoned.store(true, Ordering::Release);
            self.entry.process.force_kill();
        }
        self.entry.turn_active.store(false, Ordering::Release);
    }
}

impl AiCodexAppServerRunPool {
    /// Checks executable compatibility without credentials, business content or a model turn.
    /// Combine this advisory result with existing service readiness. Every model launch
    /// rechecks fresh image evidence; maintenance deletion bypasses only version admission.
    pub async fn check_version_readiness(
        &self,
        registration: &AiCodexAppServerRegistration,
    ) -> AiCodexAppServerVersionReadiness {
        if registration.supported_versions.is_none() {
            return AiCodexAppServerVersionReadiness::NotDeclared;
        }
        let observation = tokio::time::timeout(
            self.inner.limits.startup_timeout,
            self.inner.factory.observe_version(registration),
        )
        .await
        .unwrap_or_else(|_| AiCodexAppServerVersionObservation::probe_failed());
        registration.version_readiness(&observation)
    }

    /// Creates a bounded exact-run process pool.
    pub fn new(
        factory: Arc<dyn AiCodexAppServerRunProcessFactory>,
        limits: AiCodexAppServerRunLimits,
    ) -> Self {
        Self {
            inner: Arc::new(RunPoolInner {
                factory,
                limits,
                admission: Arc::new(Semaphore::new(limits.maximum_processes)),
                registration_identities: Mutex::new(BTreeMap::new()),
                entries: Mutex::new(BTreeMap::new()),
            }),
        }
    }

    /// Whether the trusted process factory implements one exact closed launch
    /// profile.
    pub fn supports_launch_profile(&self, profile: AiCodexAppServerLaunchProfile) -> bool {
        self.inner.factory.supports_launch_profile(profile)
    }

    /// Explicit immutable owning-factory attestation for final protected text/image delivery.
    /// This alone grants no egress, budget, resource access or execution authority.
    pub fn supports_tool_result_source_delivery(&self) -> bool {
        self.inner.factory.supports_tool_result_source_delivery()
    }

    async fn create_empty_thread(
        &self,
        binding: AiProviderRunBinding,
        registration: Arc<AiCodexAppServerRegistration>,
        reasoning_effort: ModelReasoningEffort,
        dynamic_tools: Vec<ModelToolDefinition>,
        web_search: Option<AiCodexAppServerWebSearchTurnConfig>,
    ) -> Result<crate::AiProviderSessionCursor, ProviderError> {
        if !self.supports_launch_profile(registration.launch_profile())
            || (!dynamic_tools.is_empty() && !registration.experimental_dynamic_tools())
            || (web_search.is_some() && !registration.launch_profile().web_search_enabled())
        {
            return Err(ProviderError::Unsupported);
        }
        registration
            .reasoning_effort_capabilities()
            .validate_reasoning_effort(registration.logical_model(), reasoning_effort)?;
        for tool in &dynamic_tools {
            tool.validate()?;
        }
        let entry = self.entry(binding, registration.clone()).await?;
        if entry.turn_count.load(Ordering::Acquire) != 0 {
            return Err(ProviderError::Rejected);
        }
        if entry
            .turn_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(ProviderError::Rejected);
        }
        {
            let mut activation = entry.empty_thread.lock().await;
            if !matches!(*activation, EmptyThreadActivation::Vacant) {
                entry.turn_active.store(false, Ordering::Release);
                return Err(ProviderError::Rejected);
            }
            *activation = EmptyThreadActivation::Creating;
        }
        let outcome = tokio::time::timeout(
            self.inner.limits.startup_timeout,
            entry.process.create_empty_thread(
                registration.logical_model(),
                reasoning_effort,
                registration.bootstrap_instructions(),
                dynamic_tools.clone(),
                web_search.clone(),
            ),
        )
        .await;
        entry.turn_active.store(false, Ordering::Release);
        match outcome {
            Ok(Ok(cursor)) if cursor.kind() == "codex.app_server.thread.v2" => {
                *entry.empty_thread.lock().await = EmptyThreadActivation::Available {
                    cursor_fingerprint: cursor.fingerprint(),
                    bootstrap_fingerprint: registration
                        .bootstrap_instructions()
                        .fingerprint()
                        .to_owned(),
                    reasoning_effort,
                    dynamic_tools,
                    web_search,
                };
                Ok(cursor)
            }
            Ok(Ok(_)) => {
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                Err(ProviderError::Classified(
                    AiProviderFailureCategory::ProtocolViolation,
                ))
            }
            Ok(Err(error)) => {
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                Err(error)
            }
            Err(_) => {
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                Err(provider_timeout_error())
            }
        }
    }

    async fn discard_empty_thread(
        &self,
        binding: AiProviderRunBinding,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        let entry = self
            .inner
            .entries
            .lock()
            .await
            .get(&binding)
            .cloned()
            .ok_or(ProviderError::Rejected)?;
        if entry
            .turn_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(ProviderError::Rejected);
        }
        let cursor_matches = {
            let activation = entry.empty_thread.lock().await;
            matches!(
                &*activation,
                EmptyThreadActivation::Available {
                    cursor_fingerprint,
                    ..
                } if cursor_fingerprint == &cursor.fingerprint()
            )
        };
        if !cursor_matches {
            entry.turn_active.store(false, Ordering::Release);
            self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                .await;
            return Err(ProviderError::Rejected);
        }
        let result = tokio::time::timeout(
            self.inner.limits.shutdown_timeout,
            entry.process.delete_thread(cursor),
        )
        .await;
        entry.turn_active.store(false, Ordering::Release);
        match result {
            Ok(Ok(())) => {
                *entry.empty_thread.lock().await = EmptyThreadActivation::Consumed;
                Ok(())
            }
            Ok(Err(error)) => {
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                Err(error)
            }
            Err(_) => {
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                Err(provider_timeout_error())
            }
        }
    }

    async fn delete_or_confirm_detached_thread_absent(
        &self,
        registration: Arc<AiCodexAppServerRegistration>,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        if !self.supports_launch_profile(registration.launch_profile()) {
            return Err(ProviderError::Unsupported);
        }
        let permit = self
            .inner
            .admission
            .clone()
            .try_acquire_owned()
            .map_err(|_| ProviderError::RateLimited)?;
        let process = tokio::time::timeout(
            self.inner.limits.startup_timeout,
            self.inner.factory.launch(registration.clone()),
        )
        .await
        .map_err(|_| provider_timeout_error())??;
        // A delete acknowledgement or error code alone is not the cleanup
        // proof. Always confirm through a fresh content-discarding index scan.
        let _ = tokio::time::timeout(
            self.inner.limits.shutdown_timeout,
            process.delete_thread(cursor),
        )
        .await;
        let _ = tokio::time::timeout(
            self.inner.limits.shutdown_timeout,
            process.shutdown(AiProviderRunCloseReason::Completed),
        )
        .await;
        drop(process);
        let process = tokio::time::timeout(
            self.inner.limits.startup_timeout,
            self.inner.factory.launch(registration),
        )
        .await
        .map_err(|_| provider_timeout_error())??;
        let confirmation = match tokio::time::timeout(
            self.inner.limits.startup_timeout,
            process.confirm_thread_absent(cursor),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(provider_timeout_error()),
        };
        let _ = tokio::time::timeout(
            self.inner.limits.shutdown_timeout,
            process.shutdown(AiProviderRunCloseReason::Completed),
        )
        .await;
        drop(process);
        drop(permit);
        confirmation
    }

    /// Starts one fresh turn, reusing the exact run's existing process.
    ///
    /// This operation does not retain or resume a provider thread. It offers no
    /// application tools, and the returned stream remains subject to the
    /// ordinary provider executor's egress, budget, usage, and fence checks.
    ///
    /// # Errors
    ///
    /// Fails for invalid input, capacity exhaustion, a registration/model swap,
    /// a concurrent turn, the per-run turn ceiling, launch timeout, or process
    /// failure.
    pub(crate) async fn start_fresh_turn(
        &self,
        binding: AiProviderRunBinding,
        registration: Arc<AiCodexAppServerRegistration>,
        dispatch: impl Into<AiCodexAppServerTurnDispatch>,
    ) -> Result<ProviderEventStream, ProviderError> {
        let dispatch = dispatch.into();
        let input = dispatch.turn_input();
        input.validate()?;
        registration
            .reasoning_effort_capabilities()
            .validate_reasoning_effort(registration.logical_model(), input.reasoning_effort())?;
        if input.model() != registration.logical_model() {
            return Err(ProviderError::Rejected);
        }
        let entry = self.entry(binding, registration).await?;
        if entry
            .turn_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(ProviderError::Rejected);
        }
        let previous = entry.turn_count.fetch_add(1, Ordering::AcqRel);
        if previous >= self.inner.limits.maximum_turns_per_run {
            entry.turn_count.fetch_sub(1, Ordering::AcqRel);
            entry.turn_active.store(false, Ordering::Release);
            return Err(ProviderError::RateLimited);
        }
        let turn_deadline = tokio::time::Instant::now() + self.inner.limits.turn_timeout;
        let stream =
            match tokio::time::timeout_at(turn_deadline, entry.process.start_fresh_turn(dispatch))
                .await
            {
                Ok(Ok(stream)) => stream,
                Ok(Err(error)) => {
                    entry.turn_active.store(false, Ordering::Release);
                    self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                        .await;
                    return Err(error);
                }
                Err(_) => {
                    entry.turn_active.store(false, Ordering::Release);
                    self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                        .await;
                    return Err(provider_timeout_error());
                }
            };
        let guard = ActiveTurnGuard {
            entry,
            completed: false,
        };
        let pool = self.clone();
        Ok(Box::pin(async_stream::try_stream! {
            let mut guard = guard;
            let mut stream = stream;
            let turn_timeout = tokio::time::sleep_until(turn_deadline);
            tokio::pin!(turn_timeout);
            loop {
                let next = tokio::select! {
                    _ = &mut turn_timeout => {
                        pool.invalidate(
                            binding,
                            &guard.entry,
                            AiProviderRunCloseReason::ProtocolViolation,
                        ).await;
                        guard.completed = true;
                        Err(provider_timeout_error())
                    }
                    event = stream.next() => match event {
                        Some(Ok(event)) => Ok(Some(event)),
                        Some(Err(error)) => {
                            pool.invalidate(
                                binding,
                                &guard.entry,
                                AiProviderRunCloseReason::ProtocolViolation,
                            ).await;
                            guard.completed = true;
                            Err(error)
                        }
                        None => Ok(None),
                    }
                };
                match next? {
                    Some(event) => yield event,
                    None => {
                        guard.completed = true;
                        break;
                    }
                }
            }
        }))
    }

    /// Starts the first tool-free turn directly on the exact newly bound empty
    /// thread without issuing `thread/resume`.
    pub(crate) async fn start_bound_turn(
        &self,
        binding: AiProviderRunBinding,
        registration: Arc<AiCodexAppServerRegistration>,
        session: crate::AiOpenedProviderSession,
        dispatch: impl Into<AiCodexAppServerTurnDispatch>,
    ) -> Result<ProviderEventStream, ProviderError> {
        let dispatch = dispatch.into();
        let input = dispatch.turn_input();
        input.validate()?;
        registration
            .reasoning_effort_capabilities()
            .validate_reasoning_effort(registration.logical_model(), input.reasoning_effort())?;
        if !input.tools().is_empty() {
            return Err(ProviderError::Rejected);
        }
        let entry = self
            .begin_bound_turn(binding, &registration, &session, input)
            .await?;
        let turn_deadline = tokio::time::Instant::now() + self.inner.limits.turn_timeout;
        let stream = match tokio::time::timeout_at(
            turn_deadline,
            entry.process.start_bound_turn(session, dispatch),
        )
        .await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => {
                entry.turn_active.store(false, Ordering::Release);
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                return Err(error);
            }
            Err(_) => {
                entry.turn_active.store(false, Ordering::Release);
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                return Err(provider_timeout_error());
            }
        };
        self.guard_turn_stream(binding, entry, turn_deadline, stream)
    }

    /// Starts the first experimental dynamic-tool turn directly on the exact
    /// newly bound empty thread without issuing `thread/resume`.
    pub(crate) async fn start_bound_dynamic_turn(
        &self,
        binding: AiProviderRunBinding,
        registration: Arc<AiCodexAppServerRegistration>,
        session: crate::AiOpenedProviderSession,
        dispatch: impl Into<AiCodexAppServerTurnDispatch>,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        let dispatch = dispatch.into();
        let input = dispatch.turn_input();
        input.validate()?;
        registration
            .reasoning_effort_capabilities()
            .validate_reasoning_effort(registration.logical_model(), input.reasoning_effort())?;
        if input.tools().is_empty() || !registration.experimental_dynamic_tools() {
            return Err(ProviderError::Unsupported);
        }
        let entry = self
            .begin_bound_turn(binding, &registration, &session, input)
            .await?;
        let responder = DynamicToolCallCounter::wrap(&entry, responder);
        let turn_deadline = tokio::time::Instant::now() + self.inner.limits.turn_timeout;
        let stream = match tokio::time::timeout_at(
            turn_deadline,
            entry
                .process
                .start_bound_dynamic_turn(session, dispatch, responder),
        )
        .await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => {
                entry.turn_active.store(false, Ordering::Release);
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                return Err(error);
            }
            Err(_) => {
                entry.turn_active.store(false, Ordering::Release);
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                return Err(provider_timeout_error());
            }
        };
        self.guard_turn_stream(binding, entry, turn_deadline, stream)
    }

    async fn begin_bound_turn(
        &self,
        binding: AiProviderRunBinding,
        registration: &AiCodexAppServerRegistration,
        session: &crate::AiOpenedProviderSession,
        input: &AiCodexAppServerTurnInput,
    ) -> Result<Arc<RunEntry>, ProviderError> {
        let input_instruction_fingerprint = input.instruction_fingerprint()?;
        if session.activation() != crate::AiProviderSessionActivation::NewlyBoundEmpty {
            return Err(bound_turn_rejected(
                crate::AiCodexBoundTurnRejection::ActivationNotNewlyBound,
            ));
        }
        if !opened_session_matches(binding, registration, session) {
            return Err(bound_turn_rejected(
                crate::AiCodexBoundTurnRejection::OpenedSessionMismatch,
            ));
        }
        if !retained_session_matches_effort(registration, session, input.reasoning_effort()) {
            return Err(bound_turn_rejected(
                crate::AiCodexBoundTurnRejection::ReasoningEffortMismatch,
            ));
        }
        if input.model() != registration.logical_model() {
            return Err(bound_turn_rejected(
                crate::AiCodexBoundTurnRejection::ModelMismatch,
            ));
        }
        let Some(entry) = self.inner.entries.lock().await.get(&binding).cloned() else {
            return Err(bound_turn_rejected(
                crate::AiCodexBoundTurnRejection::ProcessBindingMissing,
            ));
        };
        if entry.is_poisoned() {
            return Err(bound_turn_rejected(
                crate::AiCodexBoundTurnRejection::ProcessPoisoned,
            ));
        }
        if entry.registration_identity != registration.identity() {
            return Err(bound_turn_rejected(
                crate::AiCodexBoundTurnRejection::RegistrationIdentityMismatch,
            ));
        }
        if entry
            .turn_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(bound_turn_rejected(
                crate::AiCodexBoundTurnRejection::TurnAlreadyActive,
            ));
        }
        let activation_rejection = {
            let mut activation = entry.empty_thread.lock().await;
            match &*activation {
                EmptyThreadActivation::Available {
                    cursor_fingerprint,
                    bootstrap_fingerprint,
                    reasoning_effort,
                    dynamic_tools,
                    web_search,
                } => {
                    if cursor_fingerprint != &session.cursor().fingerprint() {
                        Some(crate::AiCodexBoundTurnRejection::CursorFingerprintMismatch)
                    } else if bootstrap_fingerprint != &input_instruction_fingerprint {
                        Some(crate::AiCodexBoundTurnRejection::BootstrapFingerprintMismatch)
                    } else if *reasoning_effort != input.reasoning_effort() {
                        Some(crate::AiCodexBoundTurnRejection::ReasoningEffortMismatch)
                    } else if dynamic_tools != input.tools()
                        || web_search.as_ref() != input.web_search()
                    {
                        Some(crate::AiCodexBoundTurnRejection::FrozenDefinitionMismatch)
                    } else {
                        *activation = EmptyThreadActivation::Consumed;
                        None
                    }
                }
                EmptyThreadActivation::Vacant
                | EmptyThreadActivation::Creating
                | EmptyThreadActivation::Consumed => {
                    Some(crate::AiCodexBoundTurnRejection::ActivationUnavailable)
                }
            }
        };
        if let Some(reason) = activation_rejection {
            entry.turn_active.store(false, Ordering::Release);
            self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                .await;
            return Err(bound_turn_rejected(reason));
        }
        let previous = entry.turn_count.fetch_add(1, Ordering::AcqRel);
        if previous >= self.inner.limits.maximum_turns_per_run {
            entry.turn_count.fetch_sub(1, Ordering::AcqRel);
            entry.turn_active.store(false, Ordering::Release);
            self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                .await;
            return Err(ProviderError::RateLimited);
        }
        Ok(entry)
    }

    fn guard_turn_stream(
        &self,
        binding: AiProviderRunBinding,
        entry: Arc<RunEntry>,
        turn_deadline: tokio::time::Instant,
        stream: ProviderEventStream,
    ) -> Result<ProviderEventStream, ProviderError> {
        let guard = ActiveTurnGuard {
            entry,
            completed: false,
        };
        let pool = self.clone();
        Ok(Box::pin(async_stream::try_stream! {
            let mut guard = guard;
            let mut stream = stream;
            let turn_timeout = tokio::time::sleep_until(turn_deadline);
            tokio::pin!(turn_timeout);
            loop {
                let next = tokio::select! {
                    _ = &mut turn_timeout => {
                        pool.invalidate(
                            binding,
                            &guard.entry,
                            AiProviderRunCloseReason::ProtocolViolation,
                        ).await;
                        guard.completed = true;
                        Err(provider_timeout_error())
                    }
                    event = stream.next() => match event {
                        Some(Ok(event)) => Ok(Some(event)),
                        Some(Err(error)) => {
                            pool.invalidate(
                                binding,
                                &guard.entry,
                                AiProviderRunCloseReason::ProtocolViolation,
                            ).await;
                            guard.completed = true;
                            Err(error)
                        }
                        None => Ok(None),
                    }
                };
                match next? {
                    Some(event) => yield event,
                    None => {
                        guard.completed = true;
                        break;
                    }
                }
            }
        }))
    }

    pub(crate) async fn start_retained_turn(
        &self,
        binding: AiProviderRunBinding,
        registration: Arc<AiCodexAppServerRegistration>,
        session: crate::AiOpenedProviderSession,
        dispatch: impl Into<AiCodexAppServerTurnDispatch>,
    ) -> Result<ProviderEventStream, ProviderError> {
        let dispatch = dispatch.into();
        let input = dispatch.turn_input();
        input.validate()?;
        registration
            .reasoning_effort_capabilities()
            .validate_reasoning_effort(registration.logical_model(), input.reasoning_effort())?;
        if input.model() != registration.logical_model()
            || session.activation() != crate::AiProviderSessionActivation::ExistingRetained
            || !opened_session_matches(binding, &registration, &session)
            || !retained_session_matches_effort(&registration, &session, input.reasoning_effort())
        {
            return Err(ProviderError::Rejected);
        }
        let entry = self.entry(binding, registration).await?;
        if entry
            .turn_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(ProviderError::Rejected);
        }
        let previous = entry.turn_count.fetch_add(1, Ordering::AcqRel);
        if previous >= self.inner.limits.maximum_turns_per_run {
            entry.turn_count.fetch_sub(1, Ordering::AcqRel);
            entry.turn_active.store(false, Ordering::Release);
            return Err(ProviderError::RateLimited);
        }
        let turn_deadline = tokio::time::Instant::now() + self.inner.limits.turn_timeout;
        let stream = match tokio::time::timeout_at(
            turn_deadline,
            entry.process.start_retained_turn(session, dispatch),
        )
        .await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => {
                entry.turn_active.store(false, Ordering::Release);
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                return Err(error);
            }
            Err(_) => {
                entry.turn_active.store(false, Ordering::Release);
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                return Err(provider_timeout_error());
            }
        };
        let guard = ActiveTurnGuard {
            entry,
            completed: false,
        };
        let pool = self.clone();
        Ok(Box::pin(async_stream::try_stream! {
            let mut guard = guard;
            let mut stream = stream;
            let turn_timeout = tokio::time::sleep_until(turn_deadline);
            tokio::pin!(turn_timeout);
            loop {
                let next = tokio::select! {
                    _ = &mut turn_timeout => {
                        pool.invalidate(
                            binding,
                            &guard.entry,
                            AiProviderRunCloseReason::ProtocolViolation,
                        ).await;
                        guard.completed = true;
                        Err(provider_timeout_error())
                    }
                    event = stream.next() => match event {
                        Some(Ok(event)) => Ok(Some(event)),
                        Some(Err(error)) => {
                            pool.invalidate(
                                binding,
                                &guard.entry,
                                AiProviderRunCloseReason::ProtocolViolation,
                            ).await;
                            guard.completed = true;
                            Err(error)
                        }
                        None => Ok(None),
                    }
                };
                match next? {
                    Some(event) => yield event,
                    None => {
                        guard.completed = true;
                        break;
                    }
                }
            }
        }))
    }

    /// Starts one experimental dynamic-tool turn on the exact run process.
    ///
    /// The responder is coordinator-owned and is the only path by which a
    /// provider request can receive application data. Capacity, registration,
    /// concurrency, timeout, poisoning, and kill behavior are identical to a
    /// tool-free turn.
    pub(crate) async fn start_dynamic_turn(
        &self,
        binding: AiProviderRunBinding,
        registration: Arc<AiCodexAppServerRegistration>,
        dispatch: impl Into<AiCodexAppServerTurnDispatch>,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        let dispatch = dispatch.into();
        let input = dispatch.turn_input();
        input.validate()?;
        registration
            .reasoning_effort_capabilities()
            .validate_reasoning_effort(registration.logical_model(), input.reasoning_effort())?;
        if input.model() != registration.logical_model()
            || input.tools().is_empty()
            || !registration.experimental_dynamic_tools()
        {
            return Err(ProviderError::Unsupported);
        }
        let entry = self.entry(binding, registration).await?;
        if entry
            .turn_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(ProviderError::Rejected);
        }
        let previous = entry.turn_count.fetch_add(1, Ordering::AcqRel);
        if previous >= self.inner.limits.maximum_turns_per_run {
            entry.turn_count.fetch_sub(1, Ordering::AcqRel);
            entry.turn_active.store(false, Ordering::Release);
            return Err(ProviderError::RateLimited);
        }
        let responder = DynamicToolCallCounter::wrap(&entry, responder);
        let turn_deadline = tokio::time::Instant::now() + self.inner.limits.turn_timeout;
        let stream = match tokio::time::timeout_at(
            turn_deadline,
            entry.process.start_dynamic_turn(dispatch, responder),
        )
        .await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => {
                entry.turn_active.store(false, Ordering::Release);
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                return Err(error);
            }
            Err(_) => {
                entry.turn_active.store(false, Ordering::Release);
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                return Err(provider_timeout_error());
            }
        };
        let guard = ActiveTurnGuard {
            entry,
            completed: false,
        };
        let pool = self.clone();
        Ok(Box::pin(async_stream::try_stream! {
            let mut guard = guard;
            let mut stream = stream;
            let turn_timeout = tokio::time::sleep_until(turn_deadline);
            tokio::pin!(turn_timeout);
            loop {
                let next = tokio::select! {
                    _ = &mut turn_timeout => {
                        pool.invalidate(
                            binding,
                            &guard.entry,
                            AiProviderRunCloseReason::ProtocolViolation,
                        ).await;
                        guard.completed = true;
                        Err(provider_timeout_error())
                    }
                    event = stream.next() => match event {
                        Some(Ok(event)) => Ok(Some(event)),
                        Some(Err(error)) => {
                            pool.invalidate(
                                binding,
                                &guard.entry,
                                AiProviderRunCloseReason::ProtocolViolation,
                            ).await;
                            guard.completed = true;
                            Err(error)
                        }
                        None => Ok(None),
                    }
                };
                match next? {
                    Some(event) => yield event,
                    None => {
                        guard.completed = true;
                        break;
                    }
                }
            }
        }))
    }

    pub(crate) async fn start_retained_dynamic_turn(
        &self,
        binding: AiProviderRunBinding,
        registration: Arc<AiCodexAppServerRegistration>,
        session: crate::AiOpenedProviderSession,
        dispatch: impl Into<AiCodexAppServerTurnDispatch>,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        let dispatch = dispatch.into();
        let input = dispatch.turn_input();
        input.validate()?;
        registration
            .reasoning_effort_capabilities()
            .validate_reasoning_effort(registration.logical_model(), input.reasoning_effort())?;
        if input.model() != registration.logical_model()
            || input.tools().is_empty()
            || !registration.experimental_dynamic_tools()
            || session.activation() != crate::AiProviderSessionActivation::ExistingRetained
            || !opened_session_matches(binding, &registration, &session)
            || !retained_session_matches_effort(&registration, &session, input.reasoning_effort())
        {
            return Err(ProviderError::Rejected);
        }
        let entry = self.entry(binding, registration).await?;
        if entry
            .turn_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(ProviderError::Rejected);
        }
        let previous = entry.turn_count.fetch_add(1, Ordering::AcqRel);
        if previous >= self.inner.limits.maximum_turns_per_run {
            entry.turn_count.fetch_sub(1, Ordering::AcqRel);
            entry.turn_active.store(false, Ordering::Release);
            return Err(ProviderError::RateLimited);
        }
        let responder = DynamicToolCallCounter::wrap(&entry, responder);
        let turn_deadline = tokio::time::Instant::now() + self.inner.limits.turn_timeout;
        let stream = match tokio::time::timeout_at(
            turn_deadline,
            entry
                .process
                .start_retained_dynamic_turn(session, dispatch, responder),
        )
        .await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => {
                entry.turn_active.store(false, Ordering::Release);
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                return Err(error);
            }
            Err(_) => {
                entry.turn_active.store(false, Ordering::Release);
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                return Err(provider_timeout_error());
            }
        };
        let guard = ActiveTurnGuard {
            entry,
            completed: false,
        };
        let pool = self.clone();
        Ok(Box::pin(async_stream::try_stream! {
            let mut guard = guard;
            let mut stream = stream;
            let turn_timeout = tokio::time::sleep_until(turn_deadline);
            tokio::pin!(turn_timeout);
            loop {
                let next = tokio::select! {
                    _ = &mut turn_timeout => {
                        pool.invalidate(
                            binding,
                            &guard.entry,
                            AiProviderRunCloseReason::ProtocolViolation,
                        ).await;
                        guard.completed = true;
                        Err(provider_timeout_error())
                    }
                    event = stream.next() => match event {
                        Some(Ok(event)) => Ok(Some(event)),
                        Some(Err(error)) => {
                            pool.invalidate(
                                binding,
                                &guard.entry,
                                AiProviderRunCloseReason::ProtocolViolation,
                            ).await;
                            guard.completed = true;
                            Err(error)
                        }
                        None => Ok(None),
                    }
                };
                match next? {
                    Some(event) => yield event,
                    None => {
                        guard.completed = true;
                        break;
                    }
                }
            }
        }))
    }

    async fn entry(
        &self,
        binding: AiProviderRunBinding,
        registration: Arc<AiCodexAppServerRegistration>,
    ) -> Result<Arc<RunEntry>, ProviderError> {
        if !self.supports_launch_profile(registration.launch_profile()) {
            return Err(ProviderError::Unsupported);
        }
        let mut identities = self.inner.registration_identities.lock().await;
        let identity_is_new = if let Some(identity) = identities.get(&binding) {
            if identity != registration.identity() {
                return Err(ProviderError::Rejected);
            }
            false
        } else {
            true
        };
        let mut entries = self.inner.entries.lock().await;
        if entries
            .get(&binding)
            .is_some_and(|entry| entry.is_poisoned())
        {
            entries.remove(&binding);
        }
        if let Some(entry) = entries.get(&binding) {
            debug_assert_eq!(entry.registration_identity, registration.identity());
            return Ok(entry.clone());
        }
        let owner_fingerprint = binding.owner_fingerprint();
        if entries
            .keys()
            .filter(|candidate| candidate.owner_fingerprint() == owner_fingerprint)
            .count()
            >= self.inner.limits.maximum_processes_per_owner
        {
            return Err(ProviderError::RateLimited);
        }
        let admission = self
            .inner
            .admission
            .clone()
            .try_acquire_owned()
            .map_err(|_| ProviderError::RateLimited)?;
        let launched = tokio::time::timeout(
            self.inner.limits.startup_timeout,
            self.inner.factory.launch(registration.clone()),
        )
        .await;
        let process = match launched {
            Ok(Ok(process)) => process,
            _ if registration.supported_versions.is_some() => {
                // Launch is initialization only: no thread/model operation was invoked.
                return Err(ProviderError::CodexVersionRefused(
                    AiCodexAppServerVersionReadiness::ProbeFailed,
                ));
            }
            Ok(Err(error)) => return Err(error),
            Err(_) => return Err(ProviderError::Unavailable),
        };
        let readiness = registration.version_readiness(&process.version_observation);
        if !readiness.is_ready() {
            // No thread or model operation has crossed transport. Drop kills the tree,
            // and the local admission guard releases capacity on this return.
            return Err(ProviderError::CodexVersionRefused(readiness));
        }
        let entry = Arc::new(RunEntry {
            registration_identity: registration.identity().to_owned(),
            process: Arc::new(process),
            _admission: admission,
            turn_count: AtomicU32::new(0),
            turn_active: AtomicBool::new(false),
            poisoned: AtomicBool::new(false),
            dynamic_tool_calls_in_flight: AtomicU64::new(0),
            interrupt_started: AtomicBool::new(false),
            dynamic_tool_call_after_interrupt: AtomicBool::new(false),
            empty_thread: Mutex::new(EmptyThreadActivation::Vacant),
        });
        if identity_is_new {
            identities.insert(binding, registration.identity().to_owned());
        }
        entries.insert(binding, entry.clone());
        Ok(entry)
    }

    async fn remove(&self, binding: &AiProviderRunBinding) -> Option<Arc<RunEntry>> {
        self.inner.entries.lock().await.remove(binding)
    }

    async fn invalidate(
        &self,
        binding: AiProviderRunBinding,
        expected: &Arc<RunEntry>,
        reason: AiProviderRunCloseReason,
    ) {
        let removed = {
            let mut entries = self.inner.entries.lock().await;
            if entries
                .get(&binding)
                .is_some_and(|entry| Arc::ptr_eq(entry, expected))
            {
                entries.remove(&binding)
            } else {
                None
            }
        };
        if let Some(entry) = removed {
            let _ = tokio::time::timeout(
                self.inner.limits.shutdown_timeout,
                entry.process.shutdown(reason),
            )
            .await;
        }
    }

    /// Interrupts the active turn for one exact fenced binding.
    ///
    /// This method contains no cancellation authority. Callers must first
    /// observe authoritative durable cancellation or lease loss.
    ///
    /// # Settlement provenance
    ///
    /// A confirmed interrupt of a turn with no unresolved dynamic tool call
    /// reports [`AiProviderRunInterruptOutcome::RequestedSettled`]. That is
    /// **version-observed behaviour, not a protocol promise**:
    /// `TurnInterruptResponse` is an empty object and nothing in the app-server
    /// contract guarantees discard. It rests on a measurement against
    /// `codex-cli 0.148.0` with `gpt-5.4`, interrupting mid-assistant-stream,
    /// which found that the interrupted partial turn is absent from
    /// `turn/completed` (`status=interrupted`, `items=0`), from
    /// `thread/turns/list` (the interrupted turn holds only its `userMessage`),
    /// from the on-disk rollout JSONL a later resume reloads, and from the
    /// model's context when the resumed thread is asked to quote its last line.
    /// The interrupted user message *is* retained, so a settled interrupt
    /// leaves a prompt with no reply — consistent with a durable transcript
    /// that recorded the same prompt and no answer.
    ///
    /// **Re-verify this on a Codex upgrade.** Behaviour with a dynamic tool
    /// call in flight was never measured, so an unresolved call or one first
    /// dispatched after interruption begins keeps the fail-closed
    /// [`AiProviderRunInterruptOutcome::Requested`]. A call that completed
    /// before interruption is not unresolved; the coordinator's separate
    /// durable-output guard still decides whether that turn may retain its
    /// binding.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive provider error when bounded interruption cannot
    /// be requested or confirmed.
    pub async fn interrupt_run(
        &self,
        binding: &AiProviderRunBinding,
    ) -> Result<AiProviderRunInterruptOutcome, ProviderError> {
        let entry = self.inner.entries.lock().await.get(binding).cloned();
        let Some(entry) = entry else {
            return Ok(AiProviderRunInterruptOutcome::NotActive);
        };
        if !entry.turn_active.load(Ordering::Acquire) {
            return Ok(AiProviderRunInterruptOutcome::NotActive);
        }
        entry.interrupt_started.store(true, Ordering::SeqCst);
        tokio::time::timeout(
            self.inner.limits.interrupt_timeout,
            entry.process.interrupt(),
        )
        .await
        .map_err(|_| provider_timeout_error())??;
        if entry.dynamic_tool_calls_in_flight.load(Ordering::SeqCst) == 0
            && !entry
                .dynamic_tool_call_after_interrupt
                .load(Ordering::SeqCst)
        {
            return Ok(AiProviderRunInterruptOutcome::RequestedSettled);
        }
        Ok(AiProviderRunInterruptOutcome::Requested)
    }

    /// Removes and shuts down one exact run-scoped process.
    ///
    /// The reason is diagnostic lifecycle metadata and cannot alter durable
    /// run state. The process implementation's synchronous drop-kill remains
    /// the final cleanup fallback.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive provider error when bounded shutdown cannot be
    /// confirmed.
    pub async fn close_run(
        &self,
        binding: &AiProviderRunBinding,
        reason: AiProviderRunCloseReason,
    ) -> Result<AiProviderRunCloseOutcome, ProviderError> {
        self.inner
            .registration_identities
            .lock()
            .await
            .remove(binding);
        let Some(entry) = self.remove(binding).await else {
            return Ok(AiProviderRunCloseOutcome::NotActive);
        };
        tokio::time::timeout(
            self.inner.limits.shutdown_timeout,
            entry.process.shutdown(reason),
        )
        .await
        .map_err(|_| provider_timeout_error())??;
        Ok(AiProviderRunCloseOutcome::Closed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClientMethod {
    Initialize,
    ThreadStart,
    ThreadResume,
    ThreadDelete,
    ThreadList,
    TurnStart,
    TurnInterrupt,
}

#[derive(Clone)]
struct ThreadAbsenceScanState {
    target_fingerprint: String,
    archived: bool,
    next_cursor: Option<String>,
    seen_cursor_fingerprints: BTreeSet<String>,
    pages: usize,
    records: usize,
    awaiting_response: bool,
}

impl std::fmt::Debug for ThreadAbsenceScanState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ThreadAbsenceScanState")
            .field("target", &"<opaque-reference-fingerprint>")
            .field("archived", &self.archived)
            .field(
                "next_cursor",
                &self.next_cursor.as_ref().map(|_| "<opaque>"),
            )
            .field("seen_cursor_count", &self.seen_cursor_fingerprints.len())
            .field("pages", &self.pages)
            .field("records", &self.records)
            .field("awaiting_response", &self.awaiting_response)
            .finish()
    }
}

/// Bounded provider-authored action associated with one native web-search item.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AiCodexAppServerWebSearchAction {
    /// One search query or provider-authored query batch.
    Search {
        /// Optional primary query.
        query: Option<String>,
        /// Optional provider-authored query batch.
        queries: Vec<String>,
    },
    /// Open one provider-selected result page.
    OpenPage {
        /// Optional bounded provider-observed HTTP or HTTPS page URL.
        url: Option<String>,
    },
    /// Find one pattern in a provider-selected page.
    FindInPage {
        /// Optional bounded provider-observed HTTP or HTTPS page URL.
        url: Option<String>,
        /// Optional bounded pattern.
        pattern: Option<String>,
    },
    /// Provider reported another bounded web-search action without details.
    Other,
}

/// One validated structured result exposed by a native web-search completion.
///
/// Result metadata is provider-authored and is not a trust or classification
/// proof. The adapter verifies an HTTPS URL, matching normalized host, bounded
/// text, and the active allow-domain policy before exposing it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiCodexAppServerWebSearchResult {
    domain: String,
    url: String,
    title: String,
    snippet: String,
    reference_id: String,
}

impl AiCodexAppServerWebSearchResult {
    /// Normalized result domain.
    pub fn domain(&self) -> &str {
        &self.domain
    }

    /// Validated HTTPS result URL.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Provider-authored result title.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Provider-authored result snippet.
    pub fn snippet(&self) -> &str {
        &self.snippet
    }

    /// Opaque provider result reference.
    pub fn reference_id(&self) -> &str {
        &self.reference_id
    }
}

/// One strictly admitted inbound Codex app-server envelope.
///
/// The actor admits only responses correlated to one of its closed outbound
/// methods and the exact notification allowlist documented by
/// [`AiCodexAppServerProtocolActor`]. Provider-specific payload normalization
/// remains the process implementation's responsibility.
#[derive(PartialEq)]
#[non_exhaustive]
pub enum AiCodexAppServerInbound {
    /// Successful response to one exact pending client request.
    Response {
        /// Exact JSON-RPC response ID.
        id: u64,
        /// Closed client method name associated with the response ID.
        method: &'static str,
        /// Allowlisted response fields after envelope validation.
        result: Value,
    },
    /// One bounded state-index page was validated and discarded; the actor is
    /// ready to encode the next page or archived partition request.
    ThreadAbsenceScanContinue,
    /// One reviewed read-marker notification was discarded. Adapters must
    /// produce no event or peer-liveness progress, and retain absolute deadlines.
    /// This is never usage, completion, approval, or evidence of no effect.
    IgnoredNotification,
    /// The exact protected cursor was observed in the provider state index.
    ///
    /// No provider thread metadata crosses the actor boundary.
    ThreadAbsenceTargetPresent,
    /// Both active and archived state-index partitions were exhausted without
    /// observing the exact protected cursor.
    ///
    /// This content-free outcome is the only index-based absence proof the
    /// process adapter may accept.
    ThreadAbsenceConfirmed,
    /// Exact allowlisted server notification.
    Notification {
        /// Allowlisted notification method.
        method: String,
        /// Allowlisted parameters after notification validation.
        params: Value,
    },
    /// Content-free notice that app-server reported remote control disabled
    /// during protocol initialization.
    ///
    /// The installation, server, environment, and timestamp fields are
    /// validated but deliberately not exposed through this boundary. This is
    /// protocol compatibility evidence only and grants no remote-control
    /// method or capability.
    RemoteControlDisabled,
    /// Content-free notice that app-server emitted one bounded non-fatal
    /// warning during the current correlated turn or retained resume, including
    /// a deprecation notice while the exact resume response is pending.
    ///
    /// The timestamp, optional thread reference, and warning text are
    /// validated and discarded inside the actor. No warning content or
    /// identifier crosses this boundary into events, logs, or model context.
    RuntimeWarning,
    /// Content-free lifecycle for one exact provider reasoning item.
    ///
    /// The actor accepts only an empty `content` and `summary` shape while
    /// reasoning summaries are disabled on the turn. The item identifier,
    /// payload, and timestamp are correlated and discarded inside the actor;
    /// hidden reasoning never crosses this boundary.
    ReasoningLifecycle {
        /// Whether this is the item start or terminal completion.
        completed: bool,
    },
    /// Exact native web-search item lifecycle admitted for the active turn.
    WebSearchLifecycle {
        /// Exact provider turn reference.
        turn_id: String,
        /// Opaque native web-search item/call identifier.
        call_id: String,
        /// Provider-authored action, available on completion when reported.
        action: Option<AiCodexAppServerWebSearchAction>,
        /// Bounded provider-authored query, absent on start and possibly empty
        /// on completion for non-search actions.
        query: Option<String>,
        /// Validated structured search results, empty on start, no matches, or
        /// when the provider reports only opaque forward-compatible results.
        results: Vec<AiCodexAppServerWebSearchResult>,
        /// Whether this is the terminal completion lifecycle.
        completed: bool,
    },
    /// Content-free retained-thread usage snapshot observed during an exact
    /// resume lifecycle.
    ///
    /// App-server may replay one cumulative snapshot while loading a thread.
    /// Its complete nonnegative generated shape and exact thread binding are
    /// validated, then all turn identifiers and token values are discarded so
    /// they cannot be charged again to the next run. On Codex versions that do
    /// not emit `thread/started` after `thread/resume`, this signal may complete
    /// only a typed resume after its exact correlated response is observed; it
    /// can never complete a new thread-start lifecycle.
    RetainedResumeUsageSnapshot,
    /// Exact experimental dynamic-tool server request matched to one offered
    /// definition. No other server request is admitted.
    DynamicToolCall {
        /// JSON-RPC request identifier to use only for the matching response.
        request_id: u64,
        /// Exact provider thread reference.
        thread_id: String,
        /// Exact active provider turn reference.
        turn_id: String,
        /// Schema-validated application-tool request.
        call: ProviderDynamicToolCall,
    },
    /// Offered, correlated tool request with schema-invalid model arguments.
    /// Only durable rejection is permitted; this variant cannot execute a tool.
    InvalidDynamicToolCall {
        /// JSON-RPC identifier for the matching safe correction response.
        request_id: u64,
        /// Exact provider thread reference.
        thread_id: String,
        /// Exact active turn reference.
        turn_id: String,
        /// Bounded rejected request; arguments are untrusted protected content.
        call: crate::ProviderInvalidDynamicToolCall,
    },
    /// Content-free lifecycle for one exact experimental dynamic-tool item.
    DynamicToolLifecycle {
        /// Exact provider turn reference.
        turn_id: String,
        /// Opaque dynamic-tool call/item identifier.
        call_id: String,
        /// Exact offered provider-facing tool name.
        provider_name: String,
        /// Whether this is the pre-execution start or terminal completion.
        completed: bool,
    },
}

impl std::fmt::Debug for AiCodexAppServerInbound {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Response { id, method, .. } => formatter
                .debug_struct("AiCodexAppServerInbound::Response")
                .field("id", id)
                .field("method", method)
                .field("result", &"<provider-content>")
                .finish(),
            Self::IgnoredNotification => {
                formatter.write_str("AiCodexAppServerInbound::IgnoredNotification")
            }
            Self::ThreadAbsenceScanContinue => {
                formatter.write_str("AiCodexAppServerInbound::ThreadAbsenceScanContinue")
            }
            Self::ThreadAbsenceTargetPresent => {
                formatter.write_str("AiCodexAppServerInbound::ThreadAbsenceTargetPresent")
            }
            Self::ThreadAbsenceConfirmed => {
                formatter.write_str("AiCodexAppServerInbound::ThreadAbsenceConfirmed")
            }
            Self::Notification { method, .. } => formatter
                .debug_struct("AiCodexAppServerInbound::Notification")
                .field("method", method)
                .field("params", &"<provider-content>")
                .finish(),
            Self::RemoteControlDisabled => {
                formatter.write_str("AiCodexAppServerInbound::RemoteControlDisabled")
            }
            Self::RuntimeWarning => formatter.write_str("AiCodexAppServerInbound::RuntimeWarning"),
            Self::ReasoningLifecycle { completed } => formatter
                .debug_struct("AiCodexAppServerInbound::ReasoningLifecycle")
                .field("completed", completed)
                .finish(),
            Self::WebSearchLifecycle {
                turn_id,
                call_id,
                action,
                query,
                results,
                completed,
            } => formatter
                .debug_struct("AiCodexAppServerInbound::WebSearchLifecycle")
                .field("turn_id", turn_id)
                .field("call_id", call_id)
                .field("action_present", &action.is_some())
                .field("query_present", &query.is_some())
                .field("result_count", &results.len())
                .field("completed", completed)
                .finish(),
            Self::RetainedResumeUsageSnapshot => {
                formatter.write_str("AiCodexAppServerInbound::RetainedResumeUsageSnapshot")
            }
            Self::DynamicToolCall {
                request_id,
                thread_id,
                turn_id,
                call,
            } => formatter
                .debug_struct("AiCodexAppServerInbound::DynamicToolCall")
                .field("request_id", request_id)
                .field("thread_id", thread_id)
                .field("turn_id", turn_id)
                .field("call", call)
                .finish(),
            Self::InvalidDynamicToolCall {
                request_id,
                thread_id,
                turn_id,
                call,
            } => formatter
                .debug_struct("AiCodexAppServerInbound::InvalidDynamicToolCall")
                .field("request_id", request_id)
                .field("thread_id", thread_id)
                .field("turn_id", turn_id)
                .field("call", call)
                .finish(),
            Self::DynamicToolLifecycle {
                turn_id,
                call_id,
                provider_name,
                completed,
            } => formatter
                .debug_struct("AiCodexAppServerInbound::DynamicToolLifecycle")
                .field("turn_id", turn_id)
                .field("call_id", call_id)
                .field("provider_name", provider_name)
                .field("completed", completed)
                .finish(),
        }
    }
}

/// Internal response/notification observation phase for one thread lifecycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ThreadLifecyclePhase {
    Ready,
    AwaitingResponseAndStarted,
    AwaitingResponse,
    AwaitingStarted,
    Complete,
    Deleted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ThreadLifecycleOperation {
    Start,
    Resume,
}

/// Exclusive outbound writer for one launched Codex app-server process.
///
/// Use it for all frames, including initialization, interruption and
/// shutdown. The transport must discard buffered bytes on drop and on forced
/// process termination. The writer never returns a resolved frame to the
/// host, and refuses every write after a failed or cancelled transport write.
pub struct AiCodexAppServerWriter<W> {
    state: Mutex<CodexWriterState<W>>,
}

struct CodexWriterState<W> {
    writer: W,
    poisoned: bool,
}

#[cfg(test)]
type BeforeCodexTurnWrite = Box<dyn FnOnce() -> Option<oneshot::Sender<()>>>;

#[cfg(test)]
thread_local! {
    static BEFORE_CODEX_TURN_WRITE: std::cell::RefCell<Option<BeforeCodexTurnWrite>> =
        const { std::cell::RefCell::new(None) };
}

struct CodexWriteGuard<'a> {
    poisoned: &'a mut bool,
    process: Option<&'a AiCodexAppServerLaunchedProcess>,
    armed: bool,
}

impl Drop for CodexWriteGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            *self.poisoned = true;
            if let Some(process) = self.process {
                process.force_kill();
            }
        }
    }
}

impl<W: AsyncWrite + Unpin + Send> AiCodexAppServerWriter<W> {
    /// Takes exclusive ownership of the process transport.
    pub fn new(writer: W) -> Self {
        Self {
            state: Mutex::new(CodexWriterState {
                writer,
                poisoned: false,
            }),
        }
    }

    /// Writes and flushes one content-free or marker-only actor frame.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error if the writer is poisoned or I/O fails.
    pub async fn write_frame(&self, frame: &[u8]) -> Result<(), ProviderError> {
        self.state.lock().await.write_frame(frame).await
    }
}

impl<W: AsyncWrite + Unpin> CodexWriterState<W> {
    async fn write_frame(&mut self, frame: &[u8]) -> Result<(), ProviderError> {
        self.write_guarded_frame(frame, None).await
    }

    async fn write_guarded_frame(
        &mut self,
        frame: &[u8],
        process: Option<&AiCodexAppServerLaunchedProcess>,
    ) -> Result<(), ProviderError> {
        if self.poisoned {
            return Err(ProviderError::Rejected);
        }
        let mut guard = CodexWriteGuard {
            poisoned: &mut self.poisoned,
            process,
            armed: true,
        };
        write_codex_frame(&mut self.writer, frame).await?;
        // If the kill raced an I/O poll that completed the flush, keep the
        // writer poisoned and leave the actor unregistered.
        if process.is_some_and(|process| process.kill_requested.load(Ordering::Acquire)) {
            return Err(ProviderError::Rejected);
        }
        guard.armed = false;
        Ok(())
    }

    async fn write_scoped_turn(
        &mut self,
        process: &AiCodexAppServerLaunchedProcess,
        ended: &mut oneshot::Receiver<()>,
        marker: &[u8],
        resolved: Option<(std::time::Instant, Vec<u8>)>,
    ) -> Result<(), ProviderError> {
        if let Some((deadline, frame)) = resolved {
            match write_resolved_before(deadline, self.write_scoped_frame(process, ended, &frame))
                .await
            {
                ResolvedWrite::Completed(result) => return result,
                ResolvedWrite::Abandoned => return Err(provider_timeout_error()),
                ResolvedWrite::NotStarted => {}
            }
        }
        self.write_scoped_frame(process, ended, marker).await
    }

    async fn write_scoped_frame(
        &mut self,
        process: &AiCodexAppServerLaunchedProcess,
        ended: &mut oneshot::Receiver<()>,
        frame: &[u8],
    ) -> Result<(), ProviderError> {
        let write = self.write_guarded_frame(frame, Some(process));
        tokio::pin!(write);
        tokio::select! {
            biased;
            _ = ended => Err(ProviderError::Rejected),
            result = std::future::poll_fn(|cx| {
                if process.kill_requested.load(Ordering::Acquire) {
                    return std::task::Poll::Ready(Err(ProviderError::Rejected));
                }
                write.as_mut().poll(cx)
            }) => result,
        }
    }
}

async fn write_codex_frame(
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &[u8],
) -> Result<(), ProviderError> {
    writer
        .write_all(frame)
        .await
        .map_err(|_| ProviderError::Rejected)?;
    writer.flush().await.map_err(|_| ProviderError::Rejected)
}

/// Closed app-server JSON-RPC encoder/guard.
///
/// There is intentionally no generic request builder. The provider-specific
/// process actor may emit only the explicitly typed initialization, thread,
/// turn, interruption, deletion, and dynamic-tool response methods represented
/// here. Admitted server notifications require exact lifecycle correlation;
/// all notifications except the documented generic `warning` also require the
/// complete positive signed `emittedAtMs` envelope. Codex 0.148.0 declares
/// that timestamp optional for `warning`, and a present timestamp remains
/// strictly validated. Initialization
/// negotiates one fixed opt-out profile for unused thread, MCP, and account
/// notifications; those methods remain rejected if the server emits them,
/// except the explicitly opted-in closed read-marker projection.
/// Deletion uses only its exact correlated response. An ambiguous deletion
/// failure may be followed in a separate fresh actor by the exact bounded,
/// content-discarding active-and-archived state-index absence scan. A
/// documented generic `warning` is admitted only as a content-free,
/// exact-resume- or turn-correlated, flood-bounded control event. A warning
/// never advances resume readiness. Empty reasoning-item
/// lifecycles are admitted only as content-free signals while turn-level
/// reasoning summaries remain explicitly disabled. Typed `sleep` display items
/// retain exact turn/item lifecycle bounds without granting execution authority
/// or extending the provider turn deadline. All other server-initiated
/// requests and non-allowlisted notifications fail closed, except the optional
/// closed read-marker projection in [`Self::with_ignored_read_state_notifications`].
#[derive(Debug)]
pub struct AiCodexAppServerProtocolActor {
    next_id: u64,
    pending: BTreeMap<u64, ClientMethod>,
    active_thread_id: Option<String>,
    pending_start_warning_thread_id: Option<String>,
    pending_turn_thread_id: Option<String>,
    active_turn_id: Option<String>,
    retained_model: Option<String>,
    retained_reasoning_effort: Option<ModelReasoningEffort>,
    retained_bootstrap_fingerprint: Option<String>,
    thread_web_search_domain_policy: Option<ModelWebSearchDomainPolicy>,
    thread_web_search_maximum_calls: Option<u64>,
    active_web_search_maximum_calls: Option<u64>,
    started_web_search_calls: u64,
    dynamic_tools: BTreeMap<String, ModelToolOffer>,
    dynamic_tool_projection_fingerprints: BTreeMap<String, String>,
    pending_dynamic_requests: BTreeMap<u64, (String, String)>,
    started_dynamic_calls: BTreeMap<String, String>,
    responded_dynamic_calls: BTreeMap<String, String>,
    readiness_probe_tool_id: Option<String>,
    started_items: BTreeMap<String, String>,
    started_item_timings: BTreeMap<String, i64>,
    completed_items: BTreeMap<String, String>,
    accepted_item_lifecycle_starts: usize,
    initialization_complete: bool,
    thread_lifecycle_phase: ThreadLifecyclePhase,
    thread_lifecycle_operation: Option<ThreadLifecycleOperation>,
    deleting_thread_id: Option<String>,
    thread_absence_scan: Option<ThreadAbsenceScanState>,
    retained_usage_snapshot_observed: bool,
    turn_response_observed: bool,
    turn_started_observed: bool,
    remote_control_disabled_observed: bool,
    runtime_warning_count: usize,
    runtime_warning_bytes: usize,
    maximum_frame_bytes: usize,
    ignore_read_state_notifications: bool,
    ignored_notification_count: u8,
}

impl AiCodexAppServerProtocolActor {
    /// Creates a closed protocol actor with an exact inbound/outbound frame
    /// ceiling.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] unless the ceiling is
    /// in `1..=16 MiB`.
    pub fn new(maximum_frame_bytes: usize) -> Result<Self, ProviderError> {
        if !(1..=MAXIMUM_FRAME_BYTES).contains(&maximum_frame_bytes) {
            return Err(ProviderError::InvalidConfiguration(
                "invalid Codex app-server frame limit".to_owned(),
            ));
        }
        Ok(Self {
            next_id: 1,
            pending: BTreeMap::new(),
            active_thread_id: None,
            pending_start_warning_thread_id: None,
            pending_turn_thread_id: None,
            active_turn_id: None,
            retained_model: None,
            retained_reasoning_effort: None,
            retained_bootstrap_fingerprint: None,
            thread_web_search_domain_policy: None,
            thread_web_search_maximum_calls: None,
            active_web_search_maximum_calls: None,
            started_web_search_calls: 0,
            dynamic_tools: BTreeMap::new(),
            dynamic_tool_projection_fingerprints: BTreeMap::new(),
            pending_dynamic_requests: BTreeMap::new(),
            started_dynamic_calls: BTreeMap::new(),
            responded_dynamic_calls: BTreeMap::new(),
            readiness_probe_tool_id: None,
            started_items: BTreeMap::new(),
            started_item_timings: BTreeMap::new(),
            completed_items: BTreeMap::new(),
            accepted_item_lifecycle_starts: 0,
            initialization_complete: false,
            thread_lifecycle_phase: ThreadLifecyclePhase::Ready,
            thread_lifecycle_operation: None,
            deleting_thread_id: None,
            thread_absence_scan: None,
            retained_usage_snapshot_observed: false,
            turn_response_observed: false,
            turn_started_observed: false,
            remote_control_disabled_observed: false,
            runtime_warning_count: 0,
            runtime_warning_bytes: 0,
            maximum_frame_bytes,
            ignore_read_state_notifications: false,
            ignored_notification_count: 0,
        })
    }

    /// Opts this actor into discarding only the reviewed closed
    /// `thread/readState/changed` payload on its fully bound current thread.
    ///
    /// Unknown methods, fields and marker kinds still fail closed. Cleanup and
    /// absence scans stay strict. The ignored projection has an additional 8 KiB
    /// ceiling, including whitespace. Initialization bytes are unchanged. At most
    /// 32 notifications may be ignored over the actor's lifetime; the next
    /// rejects. Adapters must discard `IgnoredNotification` without reporting
    /// progress or changing liveness, deadlines, budgets or replay decisions.
    #[must_use]
    pub fn with_ignored_read_state_notifications(mut self) -> Self {
        self.ignore_read_state_notifications = true;
        self
    }

    /// Number of reviewed notifications discarded over this actor's lifetime
    /// (bounded by 32). Rejections are not counted. No peer content is retained.
    #[must_use]
    pub fn ignored_notification_count(&self) -> u8 {
        self.ignored_notification_count
    }

    /// Encodes the one allowed stable protocol-initialization request.
    ///
    /// The actor always suppresses the exact thread-status, thread-settings,
    /// MCP-startup, and account-rate-limit notifications that this closed
    /// adapter does not consume. The host cannot alter that profile
    /// or suppress authoritative thread, turn, item, usage, dynamic-tool, or
    /// completion traffic.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error for invalid client identity, ID
    /// exhaustion, or frame-size overflow.
    pub fn initialize(
        &mut self,
        client_name: &str,
        client_title: &str,
        client_version: &str,
    ) -> Result<Vec<u8>, ProviderError> {
        if !valid_identifier(client_name)
            || client_title.trim().is_empty()
            || client_title.len() > MAXIMUM_VERSION_BYTES
            || !valid_version(client_version)
        {
            return Err(ProviderError::InvalidConfiguration(
                "invalid Codex app-server client identity".to_owned(),
            ));
        }
        self.request(
            ClientMethod::Initialize,
            "initialize",
            json!({
                "clientInfo": {
                    "name": client_name,
                    "title": client_title,
                    "version": client_version,
                },
                "capabilities": initialization_capabilities(false),
            }),
        )
    }

    /// Encodes initialization with the experimental API capability required
    /// by app-server dynamic tools and the same closed notification profile.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error for invalid client identity, ID
    /// exhaustion, or frame-size overflow.
    pub fn initialize_with_dynamic_tools(
        &mut self,
        client_name: &str,
        client_title: &str,
        client_version: &str,
    ) -> Result<Vec<u8>, ProviderError> {
        if !valid_identifier(client_name)
            || client_title.trim().is_empty()
            || client_title.len() > MAXIMUM_VERSION_BYTES
            || !valid_version(client_version)
        {
            return Err(ProviderError::InvalidConfiguration(
                "invalid Codex app-server client identity".to_owned(),
            ));
        }
        self.request(
            ClientMethod::Initialize,
            "initialize",
            json!({
                "clientInfo": {
                    "name": client_name,
                    "title": client_title,
                    "version": client_version,
                },
                "capabilities": initialization_capabilities(true),
            }),
        )
    }

    /// Encodes the one allowed post-initialization notification.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidRequest`] when the configured frame
    /// ceiling cannot contain the notification.
    pub fn initialized(&self) -> Result<Vec<u8>, ProviderError> {
        self.encode(json!({"method": "initialized", "params": {}}))
    }

    fn validate_thread_lifecycle_boundary(&self) -> Result<(), ProviderError> {
        if !self.initialization_complete
            || !self.pending.is_empty()
            || !matches!(
                self.thread_lifecycle_phase,
                ThreadLifecyclePhase::Ready | ThreadLifecyclePhase::Complete
            )
            || self.thread_lifecycle_operation.is_some()
            || self.pending_turn_thread_id.is_some()
            || self.active_turn_id.is_some()
            || self.deleting_thread_id.is_some()
            || self.turn_response_observed
            || self.turn_started_observed
            || !self.pending_dynamic_requests.is_empty()
            || !self.started_dynamic_calls.is_empty()
            || !self.responded_dynamic_calls.is_empty()
            || !self.started_items.is_empty()
            || !self.completed_items.is_empty()
            || self.accepted_item_lifecycle_starts != 0
            || self.active_web_search_maximum_calls.is_some()
            || self.started_web_search_calls != 0
        {
            return Err(ProviderError::Rejected);
        }
        Ok(())
    }

    fn begin_new_thread_lifecycle(&mut self) {
        self.active_thread_id = None;
        self.pending_start_warning_thread_id = None;
        self.thread_lifecycle_phase = ThreadLifecyclePhase::AwaitingResponseAndStarted;
        self.thread_lifecycle_operation = Some(ThreadLifecycleOperation::Start);
        self.retained_usage_snapshot_observed = false;
        self.runtime_warning_count = 0;
        self.runtime_warning_bytes = 0;
    }

    fn begin_resume_lifecycle(&mut self, thread_id: &str) {
        self.active_thread_id = Some(thread_id.to_owned());
        self.pending_start_warning_thread_id = None;
        self.thread_lifecycle_phase = ThreadLifecyclePhase::AwaitingResponseAndStarted;
        self.thread_lifecycle_operation = Some(ThreadLifecycleOperation::Resume);
        self.retained_usage_snapshot_observed = false;
        self.runtime_warning_count = 0;
        self.runtime_warning_bytes = 0;
    }

    /// Encodes an ephemeral thread start with trusted instructions kept in the
    /// protocol's developer-instruction field.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error for invalid input, ID exhaustion, or
    /// frame-size overflow.
    pub fn start_fresh_thread(
        &mut self,
        input: &AiCodexAppServerTurnInput,
    ) -> Result<Vec<u8>, ProviderError> {
        input.validate()?;
        self.validate_thread_lifecycle_boundary()?;
        if self.retained_model.is_some()
            || self.retained_reasoning_effort.is_some()
            || !self.dynamic_tools.is_empty()
            || !self.pending_dynamic_requests.is_empty()
            || !self.started_dynamic_calls.is_empty()
            || !self.responded_dynamic_calls.is_empty()
        {
            return Err(ProviderError::Rejected);
        }
        let developer_instructions = developer_instructions_with_web_search_limit(
            (!input.instructions().is_empty()).then(|| input.instructions().join("\n\n")),
            input.web_search(),
        );
        let frame = self.request(
            ClientMethod::ThreadStart,
            "thread/start",
            json!({
                "model": input.model(),
                "developerInstructions": developer_instructions,
                "ephemeral": true,
                "approvalPolicy": "never",
                "sandbox": "read-only",
                "config": closed_thread_config(input.web_search()),
            }),
        )?;
        self.begin_new_thread_lifecycle();
        self.retained_reasoning_effort = Some(input.reasoning_effort());
        self.thread_web_search_domain_policy = input
            .web_search()
            .map(|search| search.domain_policy().clone());
        self.thread_web_search_maximum_calls =
            input.web_search().map(|search| search.maximum_calls());
        Ok(frame)
    }

    /// Creates a durable empty thread before any business content is sent.
    ///
    /// The caller must durably protect and bind the returned thread cursor
    /// before calling [`Self::start_turn`]. Only the supplied immutable static
    /// bootstrap may enter `developerInstructions`; no request-local or user
    /// content is included. Reviewed dynamic-tool definitions may be installed
    /// because app-server cannot add them at resume time.
    pub fn start_persistent_empty_thread(
        &mut self,
        model: &str,
        reasoning_effort: ModelReasoningEffort,
        bootstrap: &AiCodexAppServerBootstrapInstructions,
        dynamic_tools: &[ModelToolDefinition],
    ) -> Result<Vec<u8>, ProviderError> {
        self.start_persistent_empty_thread_with_web_search(
            model,
            reasoning_effort,
            bootstrap,
            dynamic_tools,
            None,
        )
    }

    /// Creates a durable empty thread with one request-authorized native
    /// web-search configuration.
    ///
    /// Search remains disabled when `web_search` is `None`. The supplied
    /// domain policy and call ceiling are frozen into the thread and must
    /// match every retained turn on that cursor. The ceiling is also included
    /// in trusted developer instructions while the actor independently
    /// enforces it.
    pub fn start_persistent_empty_thread_with_web_search(
        &mut self,
        model: &str,
        reasoning_effort: ModelReasoningEffort,
        bootstrap: &AiCodexAppServerBootstrapInstructions,
        dynamic_tools: &[ModelToolDefinition],
        web_search: Option<&AiCodexAppServerWebSearchTurnConfig>,
    ) -> Result<Vec<u8>, ProviderError> {
        self.validate_thread_lifecycle_boundary()?;
        if !valid_identifier(model)
            || self.thread_lifecycle_phase != ThreadLifecyclePhase::Ready
            || self.active_thread_id.is_some()
            || self.retained_model.is_some()
            || self.retained_reasoning_effort.is_some()
            || self.retained_bootstrap_fingerprint.is_some()
            || !self.dynamic_tools.is_empty()
            || !self.pending_dynamic_requests.is_empty()
            || !self.started_dynamic_calls.is_empty()
            || !self.responded_dynamic_calls.is_empty()
        {
            return Err(ProviderError::Rejected);
        }
        let projected_tools = project_codex_dynamic_tools(dynamic_tools)?;
        let mut params = json!({
            "model": model,
            "developerInstructions": developer_instructions_with_web_search_limit(
                bootstrap.joined(),
                web_search,
            ),
            "ephemeral": false,
            "approvalPolicy": "never",
            "sandbox": "read-only",
            "config": closed_thread_config(web_search),
        });
        if !projected_tools.protocol_values.is_empty() {
            let params = params.as_object_mut().ok_or(ProviderError::Rejected)?;
            params.insert(
                "dynamicTools".to_owned(),
                Value::Array(projected_tools.protocol_values),
            );
            params.insert("environments".to_owned(), Value::Array(Vec::new()));
        }
        let frame = self.request(ClientMethod::ThreadStart, "thread/start", params)?;
        self.begin_new_thread_lifecycle();
        self.retained_model = Some(model.to_owned());
        self.retained_reasoning_effort = Some(reasoning_effort);
        self.retained_bootstrap_fingerprint = Some(bootstrap.fingerprint().to_owned());
        self.thread_web_search_domain_policy =
            web_search.map(|search| search.domain_policy().clone());
        self.thread_web_search_maximum_calls =
            web_search.map(AiCodexAppServerWebSearchTurnConfig::maximum_calls);
        self.dynamic_tools = projected_tools.definitions;
        self.dynamic_tool_projection_fingerprints = projected_tools.fingerprints;
        Ok(frame)
    }

    /// Resumes one exact protected thread cursor with immutable model and
    /// trusted instruction overrides.
    ///
    /// Dynamic definitions are installed only in the local protocol guard so
    /// later server requests can be matched to the binding's already-frozen
    /// tool/policy fingerprint. The current app-server resume method has no
    /// dynamic-tools field and therefore cannot change the provider-retained
    /// definition set.
    pub fn resume_thread(
        &mut self,
        cursor: &crate::AiProviderSessionCursor,
        input: &AiCodexAppServerTurnInput,
    ) -> Result<Vec<u8>, ProviderError> {
        input.validate()?;
        self.validate_thread_lifecycle_boundary()?;
        let input_instruction_fingerprint = input.instruction_fingerprint()?;
        let has_bound_retained_state = self.retained_model.is_some();
        if cursor.kind() != "codex.app_server.thread.v2"
            || !valid_reference(cursor.expose_to_provider_adapter())
            || match self.thread_lifecycle_phase {
                ThreadLifecyclePhase::Ready => self.active_thread_id.is_some(),
                ThreadLifecyclePhase::Complete => {
                    self.retained_model.is_none()
                        || self.active_thread_id.as_deref()
                            != Some(cursor.expose_to_provider_adapter())
                }
                _ => true,
            }
            || self
                .retained_model
                .as_deref()
                .is_some_and(|model| model != input.model())
            || self
                .retained_reasoning_effort
                .is_some_and(|effort| effort != input.reasoning_effort())
            || self
                .retained_bootstrap_fingerprint
                .as_deref()
                .is_some_and(|fingerprint| fingerprint != input_instruction_fingerprint.as_str())
            || !self.pending_dynamic_requests.is_empty()
            || !self.started_dynamic_calls.is_empty()
            || !self.responded_dynamic_calls.is_empty()
            || (has_bound_retained_state
                && (self.thread_web_search_domain_policy
                    != input
                        .web_search()
                        .map(|search| search.domain_policy().clone())
                    || self.thread_web_search_maximum_calls
                        != input.web_search().map(|search| search.maximum_calls())))
        {
            return Err(ProviderError::Rejected);
        }
        let projected_tools = project_codex_dynamic_tools(input.tools())?;
        let developer_instructions = developer_instructions_with_web_search_limit(
            (!input.instructions().is_empty()).then(|| input.instructions().join("\n\n")),
            input.web_search(),
        );
        if self.retained_model.is_some()
            && (self.dynamic_tools != projected_tools.definitions
                || self.dynamic_tool_projection_fingerprints != projected_tools.fingerprints)
        {
            return Err(ProviderError::Rejected);
        }
        let mut params = json!({
            "threadId": cursor.expose_to_provider_adapter(),
            "model": input.model(),
            "developerInstructions": developer_instructions,
            "approvalPolicy": "never",
            "sandbox": "read-only",
        });
        params
            .as_object_mut()
            .ok_or(ProviderError::Rejected)?
            .insert(
                "config".to_owned(),
                closed_thread_config(input.web_search()),
            );
        let frame = self.request(ClientMethod::ThreadResume, "thread/resume", params)?;
        self.begin_resume_lifecycle(cursor.expose_to_provider_adapter());
        self.retained_model = Some(input.model().to_owned());
        self.retained_reasoning_effort = Some(input.reasoning_effort());
        self.retained_bootstrap_fingerprint = Some(input_instruction_fingerprint);
        self.thread_web_search_domain_policy = input
            .web_search()
            .map(|search| search.domain_policy().clone());
        self.thread_web_search_maximum_calls =
            input.web_search().map(|search| search.maximum_calls());
        if !has_bound_retained_state {
            self.dynamic_tools = projected_tools.definitions;
            self.dynamic_tool_projection_fingerprints = projected_tools.fingerprints;
        }
        Ok(frame)
    }

    /// Deletes one exact protected thread cursor.
    pub fn delete_thread(
        &mut self,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<Vec<u8>, ProviderError> {
        self.validate_thread_lifecycle_boundary()?;
        if cursor.kind() != "codex.app_server.thread.v2"
            || !valid_reference(cursor.expose_to_provider_adapter())
            || match self.thread_lifecycle_phase {
                ThreadLifecyclePhase::Ready => self.active_thread_id.is_some(),
                ThreadLifecyclePhase::Complete => {
                    self.active_thread_id.as_deref() != Some(cursor.expose_to_provider_adapter())
                }
                _ => true,
            }
        {
            return Err(ProviderError::Rejected);
        }
        let frame = self.request(
            ClientMethod::ThreadDelete,
            "thread/delete",
            json!({"threadId": cursor.expose_to_provider_adapter()}),
        )?;
        self.thread_lifecycle_operation = None;
        self.deleting_thread_id = Some(cursor.expose_to_provider_adapter().to_owned());
        Ok(frame)
    }

    /// Starts a bounded, content-discarding scan of the complete provider
    /// state index for one exact protected thread cursor.
    ///
    /// The actor fixes `useStateDbOnly`, every source kind, stable creation
    /// ordering, the page size, both active and archived partitions, and the
    /// total page/record ceilings. Thread turns must be empty. Titles,
    /// previews, paths, and all other provider metadata are validated only as
    /// bounded frame content and discarded without crossing the actor
    /// boundary.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Rejected`] unless the actor is initialized,
    /// idle, unbound, has no pending operation, and the cursor is the exact
    /// supported kind and a bounded provider reference.
    pub fn begin_thread_absence_confirmation(
        &mut self,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<Vec<u8>, ProviderError> {
        self.validate_thread_lifecycle_boundary()?;
        if !self.initialization_complete
            || cursor.kind() != "codex.app_server.thread.v2"
            || !valid_reference(cursor.expose_to_provider_adapter())
            || self.thread_lifecycle_phase != ThreadLifecyclePhase::Ready
            || self.active_thread_id.is_some()
            || !self.pending.is_empty()
            || self.deleting_thread_id.is_some()
            || self.thread_absence_scan.is_some()
        {
            return Err(ProviderError::Rejected);
        }
        self.thread_absence_scan = Some(ThreadAbsenceScanState {
            target_fingerprint: opaque_reference_fingerprint(cursor.expose_to_provider_adapter()),
            archived: false,
            next_cursor: None,
            seen_cursor_fingerprints: BTreeSet::new(),
            pages: 0,
            records: 0,
            awaiting_response: false,
        });
        self.next_thread_absence_scan_request()
    }

    /// Encodes the next exact state-index page after a content-free
    /// [`AiCodexAppServerInbound::ThreadAbsenceScanContinue`] outcome.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Rejected`] for missing scan state, a pending
    /// response, repeated pagination cursor, or an exhausted bound.
    pub fn continue_thread_absence_confirmation(&mut self) -> Result<Vec<u8>, ProviderError> {
        self.next_thread_absence_scan_request()
    }

    fn next_thread_absence_scan_request(&mut self) -> Result<Vec<u8>, ProviderError> {
        let (archived, cursor) = {
            let scan = self
                .thread_absence_scan
                .as_mut()
                .ok_or(ProviderError::Rejected)?;
            if scan.awaiting_response
                || scan.pages >= MAXIMUM_THREAD_STATE_INDEX_PAGES
                || scan.records > MAXIMUM_THREAD_STATE_INDEX_RECORDS
            {
                return Err(ProviderError::Rejected);
            }
            if let Some(cursor) = scan.next_cursor.as_deref()
                && (!valid_reference(cursor)
                    || !scan
                        .seen_cursor_fingerprints
                        .insert(opaque_reference_fingerprint(cursor)))
            {
                return Err(ProviderError::Rejected);
            }
            scan.pages += 1;
            (scan.archived, scan.next_cursor.take())
        };
        let mut params = json!({
            "archived": archived,
            "limit": THREAD_STATE_INDEX_PAGE_SIZE,
            "sortDirection": "desc",
            "sortKey": "created_at",
            "sourceKinds": ALL_THREAD_SOURCE_KINDS,
            "useStateDbOnly": true,
        });
        if let Some(cursor) = cursor {
            params
                .as_object_mut()
                .ok_or(ProviderError::Rejected)?
                .insert("cursor".to_owned(), Value::String(cursor));
        }
        let frame = self.request(ClientMethod::ThreadList, "thread/list", params)?;
        self.thread_absence_scan
            .as_mut()
            .ok_or(ProviderError::Rejected)?
            .awaiting_response = true;
        Ok(frame)
    }

    /// Encodes one ephemeral thread start with the exact reviewed dynamic
    /// tools from this turn.
    ///
    /// # Errors
    ///
    /// Returns a safe error for an empty/duplicate tool set, invalid input,
    /// ID exhaustion, or frame-size overflow.
    pub fn start_dynamic_thread(
        &mut self,
        input: &AiCodexAppServerTurnInput,
    ) -> Result<Vec<u8>, ProviderError> {
        input.validate()?;
        self.validate_thread_lifecycle_boundary()?;
        if self.retained_model.is_some()
            || self.retained_reasoning_effort.is_some()
            || input.tools().is_empty()
            || !self.dynamic_tools.is_empty()
            || !self.pending_dynamic_requests.is_empty()
            || !self.started_dynamic_calls.is_empty()
            || !self.responded_dynamic_calls.is_empty()
        {
            return Err(ProviderError::Rejected);
        }
        let projected_tools = project_codex_dynamic_tools(input.tools())?;
        let developer_instructions = developer_instructions_with_web_search_limit(
            (!input.instructions().is_empty()).then(|| input.instructions().join("\n\n")),
            input.web_search(),
        );
        let frame = self.request(
            ClientMethod::ThreadStart,
            "thread/start",
            json!({
                "model": input.model(),
                "developerInstructions": developer_instructions,
                "ephemeral": true,
                "dynamicTools": projected_tools.protocol_values,
                "approvalPolicy": "never",
                "sandbox": "read-only",
                "config": closed_thread_config(input.web_search()),
                "environments": [],
            }),
        )?;
        self.begin_new_thread_lifecycle();
        self.retained_reasoning_effort = Some(input.reasoning_effort());
        self.thread_web_search_domain_policy = input
            .web_search()
            .map(|search| search.domain_policy().clone());
        self.thread_web_search_maximum_calls =
            input.web_search().map(|search| search.maximum_calls());
        self.dynamic_tools = projected_tools.definitions;
        self.dynamic_tool_projection_fingerprints = projected_tools.fingerprints;
        Ok(frame)
    }

    /// Encodes the only allowed successful response to an admitted dynamic
    /// tool request.
    ///
    /// Sends the exact authorized JSON text and any SDK-verified images as separate typed content
    /// items. Images use inline verified bytes; this path accepts no source URL/path or audio.
    ///
    /// # Errors
    ///
    /// Returns a safe error for an unknown/swapped request, oversized output,
    /// or frame-size overflow.
    pub fn dynamic_tool_response(
        &mut self,
        request_id: u64,
        result: &crate::ProviderDynamicToolResult,
    ) -> Result<Vec<u8>, ProviderError> {
        let Some((call_id, tool_id)) = self.pending_dynamic_requests.remove(&request_id) else {
            return Err(ProviderError::Rejected);
        };
        if call_id != result.call_id() || tool_id != result.tool_id() {
            return Err(ProviderError::Rejected);
        }
        let text = serde_json::to_string(result.output()).map_err(|_| ProviderError::Rejected)?;
        if text.len() > MAXIMUM_TEXT_BYTES {
            return Err(ProviderError::Rejected);
        }
        let mut content = vec![json!({"type":"inputText","text":text})];
        for image in result.images() {
            content.push(json!({"type":"inputText","text":serde_json::to_string(&json!({
                "capturedObservation":true,"capturedAtMs":image.reference().captured_at_ms(),
                "actionExpiresAtMs":image.reference().action_expires_at_ms(),"retainedUntilMs":image.reference().retained_until_ms(),
                "actionEvidenceRenewed":false,"historicalCurrentFlagIsCaptureTimeOnly":true
            })).map_err(|_| ProviderError::Rejected)?}));
            let encoded = base64::engine::general_purpose::STANDARD.encode(image.bytes());
            content.push(json!({"type":"inputImage","imageUrl":format!("data:{};base64,{encoded}", image.reference().mime())}));
        }
        let frame = self.encode(json!({
            "id": request_id,
            "result": {
                "contentItems": content,
                "success": true,
            }
        }))?;
        let definition = self
            .dynamic_tools
            .values()
            .map(ModelToolOffer::definition)
            .find(|definition| definition.tool_id == tool_id)
            .ok_or(ProviderError::Rejected)?;
        if self
            .responded_dynamic_calls
            .insert(call_id, definition.provider_name.clone())
            .is_some()
        {
            return Err(ProviderError::Rejected);
        }
        Ok(frame)
    }

    /// Acknowledges the exact dynamic-tool call selected by a marked
    /// host-owned readiness probe with one fixed content-free result.
    ///
    /// This method cannot acknowledge an ordinary turn, a different tool, or
    /// an already answered call. Its output is always `{"ready":true}` and
    /// therefore cannot carry application data or substitute for the
    /// coordinator-owned application-tool result path.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Rejected`] unless the active turn was created
    /// by [`AiCodexAppServerTurnInput::retained_dynamic_tool_readiness_probe`]
    /// and `request_id` names its exact expected pending tool call.
    pub fn dynamic_tool_readiness_response(
        &mut self,
        request_id: u64,
    ) -> Result<Vec<u8>, ProviderError> {
        let expected_tool_id = self
            .readiness_probe_tool_id
            .as_deref()
            .ok_or(ProviderError::Rejected)?;
        let (call_id, tool_id) = self
            .pending_dynamic_requests
            .get(&request_id)
            .filter(|(_, tool_id)| tool_id == expected_tool_id)
            .cloned()
            .ok_or(ProviderError::Rejected)?;
        let result = crate::ProviderDynamicToolResult::readiness_probe(call_id, tool_id);
        let frame = self.dynamic_tool_response(request_id, &result)?;
        self.readiness_probe_tool_id = None;
        Ok(frame)
    }

    /// Reports whether an exact retained cursor completed its resume
    /// lifecycle and may proceed to local turn preparation.
    ///
    /// A correlated `thread/resume` response alone is insufficient: the
    /// matching `thread/started` notification must also have arrived, unless
    /// the reviewed content-free retained-usage snapshot fallback completed
    /// the lifecycle. Hosts should keep reading strict actor input until this
    /// predicate becomes true before calling [`Self::start_turn`].
    #[must_use]
    pub fn retained_resume_ready(&self, cursor: &crate::AiProviderSessionCursor) -> bool {
        cursor.kind() == "codex.app_server.thread.v2"
            && self.active_thread_id.as_deref() == Some(cursor.expose_to_provider_adapter())
            && self.thread_lifecycle_phase == ThreadLifecyclePhase::Complete
            && (self.thread_lifecycle_operation.is_none()
                || (self.thread_lifecycle_operation == Some(ThreadLifecycleOperation::Resume)
                    && self.retained_usage_snapshot_observed))
            && self.pending_turn_thread_id.is_none()
            && self.active_turn_id.is_none()
            && self.deleting_thread_id.is_none()
            && !self.turn_response_observed
            && !self.turn_started_observed
    }

    /// Encodes marker-only text and SDK-verified image input for a lifecycle-complete thread.
    ///
    /// Use [`Self::write_turn`] to deliver a consuming dispatch.
    ///
    /// Trusted instructions are deliberately not copied into the user input
    /// list. No arbitrary tool, path, source URL, skill, audio, environment, approval,
    /// sandbox, or generic JSON field can be supplied through this method.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error for invalid references/input, ID
    /// exhaustion, or frame-size overflow.
    pub fn start_turn(
        &mut self,
        thread_id: &str,
        input: &AiCodexAppServerTurnInput,
    ) -> Result<Vec<u8>, ProviderError> {
        let id = self.next_id;
        let (frame, next_id) = self.prepare_turn(thread_id, input)?;
        self.next_id = next_id;
        self.register_turn(thread_id, input, id);
        Ok(frame)
    }

    fn prepare_turn(
        &self,
        thread_id: &str,
        input: &AiCodexAppServerTurnInput,
    ) -> Result<(Vec<u8>, u64), ProviderError> {
        input.validate()?;
        let input_instruction_fingerprint = input.instruction_fingerprint()?;
        let consumes_retained_resume_fallback = self.thread_lifecycle_phase
            == ThreadLifecyclePhase::Complete
            && self.thread_lifecycle_operation == Some(ThreadLifecycleOperation::Resume)
            && self.retained_usage_snapshot_observed;
        let projected_tools = project_codex_dynamic_tools(input.tools())?;
        if !valid_reference(thread_id)
            || self.active_thread_id.as_deref() != Some(thread_id)
            || self.thread_lifecycle_phase != ThreadLifecyclePhase::Complete
            || (self.thread_lifecycle_operation.is_some() && !consumes_retained_resume_fallback)
            || self
                .retained_model
                .as_deref()
                .is_some_and(|model| model != input.model())
            || self
                .retained_reasoning_effort
                .is_some_and(|effort| effort != input.reasoning_effort())
            || self
                .retained_bootstrap_fingerprint
                .as_deref()
                .is_some_and(|fingerprint| fingerprint != input_instruction_fingerprint)
            || self.dynamic_tools != projected_tools.definitions
            || self.dynamic_tool_projection_fingerprints != projected_tools.fingerprints
            || self.pending_turn_thread_id.is_some()
            || self.active_turn_id.is_some()
            || self.turn_response_observed
            || self.turn_started_observed
            || !self.started_items.is_empty()
            || !self.completed_items.is_empty()
            || self.accepted_item_lifecycle_starts != 0
            || self.readiness_probe_tool_id.is_some()
            || self.thread_web_search_domain_policy
                != input
                    .web_search()
                    .map(|search| search.domain_policy().clone())
            || self.thread_web_search_maximum_calls
                != input.web_search().map(|search| search.maximum_calls())
            || self.active_web_search_maximum_calls.is_some()
            || self.started_web_search_calls != 0
        {
            return Err(ProviderError::InvalidRequest);
        }
        let id = self.next_id;
        let next_id = id.checked_add(1).ok_or(ProviderError::Rejected)?;
        if self.pending.contains_key(&id) {
            return Err(ProviderError::Rejected);
        }
        let params = Self::turn_params(thread_id, input, input.input())?;
        let frame = self.encode(json!({"id": id, "method": "turn/start", "params": params}))?;
        Ok((frame, next_id))
    }

    fn register_turn(&mut self, thread_id: &str, input: &AiCodexAppServerTurnInput, id: u64) {
        let previous = self.pending.insert(id, ClientMethod::TurnStart);
        debug_assert!(previous.is_none());
        self.thread_lifecycle_operation = None;
        self.pending_turn_thread_id = Some(thread_id.to_owned());
        self.readiness_probe_tool_id = input.readiness_probe_tool_id.clone();
        self.runtime_warning_count = 0;
        self.runtime_warning_bytes = 0;
        self.active_web_search_maximum_calls =
            input.web_search().map(|search| search.maximum_calls());
        self.started_web_search_calls = 0;
    }

    /// Consumes a dispatch and writes one `turn/start` frame.
    ///
    /// The marker frame is checked against this actor's full frame ceiling.
    /// Resolved data is written only once, inside the writer lock and within
    /// the dispatch's freshness bound. Otherwise the marker frame is written.
    /// Both scoped forms check the process and dispatch scope at the writer.
    /// The actor retires the request ID before attempting transport and
    /// registers the pending turn only after the write and flush succeed.
    /// A failed or cancelled transport write poisons the writer, with
    /// synchronous process-tree termination for scoped writes. A kill
    /// requested during a write cannot retract bytes already on the wire.
    /// If the write completes before the guard observes the kill, the frame
    /// is registered in the same poll as the successful flush.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error for invalid lifecycle, input or source
    /// authorization, a closed dispatch, frame overflow, or failed transport.
    pub async fn write_turn<W: AsyncWrite + Unpin + Send>(
        &mut self,
        thread_id: &str,
        dispatch: AiCodexAppServerTurnDispatch,
        writer: &AiCodexAppServerWriter<W>,
    ) -> Result<(), ProviderError> {
        let AiCodexAppServerTurnDispatch {
            input,
            resolved,
            scope,
        } = dispatch;
        let mut writer = writer.state.lock().await;
        if writer.poisoned {
            return Err(ProviderError::Rejected);
        }
        input.authorize_tool_source_delivery().await?;
        let scope = match scope {
            Some(mut scope) => {
                let process = scope.process.upgrade().ok_or(ProviderError::Rejected)?;
                if !matches!(
                    scope.ended.try_recv(),
                    Err(oneshot::error::TryRecvError::Empty)
                ) || process.kill_requested.load(Ordering::Acquire)
                {
                    return Err(ProviderError::Rejected);
                }
                Some((scope, process))
            }
            None if resolved.is_some() => return Err(ProviderError::Rejected),
            None => None,
        };
        let id = self.next_id;
        let (marker, next_id) = self.prepare_turn(thread_id, &input)?;
        let resolved = resolved.and_then(|resolved| {
            let mut text = input.input().to_vec();
            for (index, replacement) in resolved.replacements {
                text[index] = replacement;
            }
            if !input.text_fits(&text) {
                return None;
            }
            let params = Self::turn_params(thread_id, &input, &text).ok()?;
            let frame = self
                .encode(json!({"id": id, "method": "turn/start", "params": params}))
                .ok()?;
            Some((resolved.deadline, frame))
        });
        #[cfg(test)]
        let _active_at_boundary = BEFORE_CODEX_TURN_WRITE
            .take()
            .and_then(|before_write| before_write());
        self.next_id = next_id;
        if let Some((mut scope, process)) = scope {
            writer
                .write_scoped_turn(&process, &mut scope.ended, &marker, resolved)
                .await?;
        } else {
            writer.write_frame(&marker).await?;
        }
        self.register_turn(thread_id, &input, id);
        Ok(())
    }

    fn turn_params(
        thread_id: &str,
        input: &AiCodexAppServerTurnInput,
        text: &[String],
    ) -> Result<Value, ProviderError> {
        let mut params = json!({
            "threadId": thread_id,
            "input": input.protocol_input(text)?,
            "summary": "none",
        });
        if let Some(effort) = input.reasoning_effort().wire_value() {
            params
                .as_object_mut()
                .ok_or(ProviderError::Rejected)?
                .insert("effort".to_owned(), Value::String(effort.to_owned()));
        }
        if !input.tools().is_empty() {
            params
                .as_object_mut()
                .ok_or(ProviderError::Rejected)?
                .insert("environments".to_owned(), Value::Array(Vec::new()));
        }
        Ok(params)
    }

    /// Encodes interruption for one exact active thread and turn.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error for invalid references, ID exhaustion,
    /// or frame-size overflow.
    pub fn interrupt_turn(
        &mut self,
        thread_id: &str,
        turn_id: &str,
    ) -> Result<Vec<u8>, ProviderError> {
        if !valid_reference(thread_id)
            || !valid_reference(turn_id)
            || self.active_thread_id.as_deref() != Some(thread_id)
            || self.active_turn_id.as_deref() != Some(turn_id)
        {
            return Err(ProviderError::InvalidRequest);
        }
        self.request(
            ClientMethod::TurnInterrupt,
            "turn/interrupt",
            json!({"threadId": thread_id, "turnId": turn_id}),
        )
    }

    fn request(
        &mut self,
        method: ClientMethod,
        name: &'static str,
        params: Value,
    ) -> Result<Vec<u8>, ProviderError> {
        let id = self.next_id;
        let next_id = self.next_id.checked_add(1).ok_or(ProviderError::Rejected)?;
        let encoded = self.encode(json!({"id": id, "method": name, "params": params}))?;
        if self.pending.insert(id, method).is_some() {
            return Err(ProviderError::Rejected);
        }
        self.next_id = next_id;
        Ok(encoded)
    }

    fn encode(&self, value: Value) -> Result<Vec<u8>, ProviderError> {
        let mut encoded = serde_json::to_vec(&value).map_err(|_| ProviderError::InvalidRequest)?;
        encoded.push(b'\n');
        if encoded.len() > self.maximum_frame_bytes {
            return Err(ProviderError::InvalidRequest);
        }
        Ok(encoded)
    }

    /// Admits one exact bounded inbound response or allowlisted notification.
    ///
    /// Every server-initiated request, uncorrelated response, provider error,
    /// forbidden item kind, non-empty reasoning content, and unknown
    /// notification is rejected, except the explicitly opted-in closed read-marker
    /// projection (see [`Self::with_ignored_read_state_notifications`]).
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Rejected`] for every malformed, uncorrelated,
    /// unsupported, or oversized frame.
    pub fn accept(&mut self, frame: &[u8]) -> Result<AiCodexAppServerInbound, ProviderError> {
        if frame.is_empty() || frame.len() > self.maximum_frame_bytes {
            return Err(ProviderError::Rejected);
        }
        let value: Value = serde_json::from_slice(frame).map_err(|_| ProviderError::Rejected)?;
        let object = value.as_object().ok_or(ProviderError::Rejected)?;
        if object.contains_key("method") && object.contains_key("id") {
            if object
                .keys()
                .any(|key| !matches!(key.as_str(), "id" | "method" | "params"))
                || object.get("method").and_then(Value::as_str) != Some("item/tool/call")
            {
                return Err(ProviderError::Rejected);
            }
            let request_id = object
                .get("id")
                .and_then(Value::as_u64)
                .ok_or(ProviderError::Rejected)?;
            let params = object
                .get("params")
                .and_then(Value::as_object)
                .ok_or(ProviderError::Rejected)?;
            if self.pending_dynamic_requests.contains_key(&request_id)
                || params.keys().any(|key| {
                    !matches!(
                        key.as_str(),
                        "arguments" | "callId" | "namespace" | "threadId" | "tool" | "turnId"
                    )
                })
                || params
                    .get("namespace")
                    .is_some_and(|value| !value.is_null())
            {
                return Err(ProviderError::Rejected);
            }
            let call_id = params
                .get("callId")
                .and_then(Value::as_str)
                .filter(|value| valid_reference(value))
                .ok_or(ProviderError::Rejected)?;
            let thread_id = params
                .get("threadId")
                .and_then(Value::as_str)
                .filter(|value| valid_reference(value))
                .ok_or(ProviderError::Rejected)?;
            let turn_id = params
                .get("turnId")
                .and_then(Value::as_str)
                .filter(|value| valid_reference(value))
                .ok_or(ProviderError::Rejected)?;
            let tool_name = params
                .get("tool")
                .and_then(Value::as_str)
                .ok_or(ProviderError::Rejected)?;
            let offer = self
                .dynamic_tools
                .get(tool_name)
                .ok_or(ProviderError::Rejected)?;
            if self.started_dynamic_calls.get(call_id).map(String::as_str) != Some(tool_name) {
                return Err(ProviderError::Rejected);
            }
            self.validate_active_turn(thread_id, turn_id)?;
            let arguments = params
                .get("arguments")
                .cloned()
                .ok_or(ProviderError::Rejected)?;
            let validator = offer.validator()?;
            let invalid_arguments = !arguments.is_object() || !validator.is_valid(&arguments);
            let inbound = if invalid_arguments {
                AiCodexAppServerInbound::InvalidDynamicToolCall {
                    request_id,
                    thread_id: thread_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    call: crate::ProviderInvalidDynamicToolCall::from_offer(
                        turn_id, call_id, offer, arguments,
                    )?,
                }
            } else {
                AiCodexAppServerInbound::DynamicToolCall {
                    request_id,
                    thread_id: thread_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    call: ProviderDynamicToolCall::from_offer(turn_id, call_id, offer, arguments)?,
                }
            };
            self.pending_dynamic_requests.insert(
                request_id,
                (call_id.to_owned(), offer.definition().tool_id.clone()),
            );
            return Ok(inbound);
        }
        if let Some(id) = object.get("id").and_then(Value::as_u64) {
            if object
                .keys()
                .any(|key| !matches!(key.as_str(), "id" | "result" | "error"))
                || object.contains_key("result") == object.contains_key("error")
            {
                return Err(ProviderError::Rejected);
            }
            let method = self.pending.remove(&id).ok_or(ProviderError::Rejected)?;
            if object.contains_key("error") {
                return Err(ProviderError::Rejected);
            }
            let result = object
                .get("result")
                .filter(|result| result.is_object())
                .ok_or(ProviderError::Rejected)?;
            if let Some(inbound) = self.accept_correlated_response(method, result)? {
                return Ok(inbound);
            }
            let result = match method {
                ClientMethod::ThreadStart | ClientMethod::ThreadResume => {
                    project_thread_snapshot(result)
                }
                ClientMethod::TurnStart => json!({"turn": project_turn_snapshot(&result["turn"])}),
                ClientMethod::Initialize
                | ClientMethod::ThreadDelete
                | ClientMethod::TurnInterrupt => json!({}),
                // The state-index response always takes the typed path above.
                ClientMethod::ThreadList => return Err(ProviderError::Rejected),
            };
            return Ok(AiCodexAppServerInbound::Response {
                id,
                method: client_method_name(method),
                result,
            });
        }
        let notification: CodexAppServerNotificationEnvelope =
            serde_json::from_slice(frame).map_err(|_| ProviderError::Rejected)?;
        notification.validate()?;
        if self.ignore_read_state_notifications && notification.method == "thread/readState/changed"
        {
            return self.ignore_read_state_notification(frame);
        }
        if notification.method == REMOTE_CONTROL_STATUS_CHANGED {
            return self.accept_disabled_remote_control_status(notification);
        }
        if notification.method == DEPRECATION_NOTICE {
            return self.accept_deprecation_notice(notification);
        }
        if notification.method == RUNTIME_WARNING {
            return self.accept_runtime_warning(notification);
        }
        let method = Some(notification.method.as_str())
            .filter(|method| allowed_notification(method))
            .ok_or(ProviderError::Rejected)?;
        let params = notification.params;
        if method == THREAD_TOKEN_USAGE_UPDATED && self.active_turn_id.is_none() {
            return self.accept_retained_usage_snapshot(&params);
        }
        if matches!(method, "item/started" | "item/completed")
            && params
                .get("item")
                .and_then(Value::as_object)
                .and_then(|item| item.get("type"))
                .and_then(Value::as_str)
                == Some("dynamicToolCall")
        {
            return self.accept_dynamic_tool_lifecycle(method, &params);
        }
        if matches!(method, "item/started" | "item/completed")
            && params
                .get("item")
                .and_then(Value::as_object)
                .and_then(|item| item.get("type"))
                .and_then(Value::as_str)
                == Some("reasoning")
        {
            return self.accept_empty_reasoning_lifecycle(method, &params);
        }
        if matches!(method, "item/started" | "item/completed")
            && params
                .get("item")
                .and_then(Value::as_object)
                .and_then(|item| item.get("type"))
                .and_then(Value::as_str)
                == Some("webSearch")
        {
            return self.accept_web_search_lifecycle(method, &params);
        }
        if matches!(method, "item/started" | "item/completed")
            && params.pointer("/item/type").and_then(Value::as_str) == Some("sleep")
        {
            return self.accept_sleep_lifecycle(method, &params);
        }
        validate_allowed_notification(method, &params)?;
        self.accept_notification_binding(method, &params)?;
        if method == "turn/completed" {
            if (params.pointer("/turn/status").and_then(Value::as_str) == Some("completed")
                && self.started_items.values().any(|kind| kind == "sleep"))
                || !self.pending_dynamic_requests.is_empty()
                || !self.started_dynamic_calls.is_empty()
                || !self.responded_dynamic_calls.is_empty()
                || self.readiness_probe_tool_id.is_some()
                || self
                    .started_items
                    .values()
                    .any(|item_type| item_type == "webSearch")
            {
                return Err(ProviderError::Rejected);
            }
            if self.retained_model.is_none() {
                self.retained_reasoning_effort = None;
                self.thread_web_search_domain_policy = None;
                self.thread_web_search_maximum_calls = None;
                self.dynamic_tools.clear();
                self.dynamic_tool_projection_fingerprints.clear();
            }
            self.pending_turn_thread_id = None;
            self.active_turn_id = None;
            self.turn_response_observed = false;
            self.turn_started_observed = false;
            self.runtime_warning_count = 0;
            self.runtime_warning_bytes = 0;
            self.active_web_search_maximum_calls = None;
            self.started_web_search_calls = 0;
            self.started_items.clear();
            self.started_item_timings.clear();
            self.completed_items.clear();
            self.accepted_item_lifecycle_starts = 0;
        }
        let params = match method {
            "thread/started" => project_thread_snapshot(&params),
            "turn/started" | "turn/completed" => json!({
                "threadId": params["threadId"],
                "turn": project_turn_snapshot(&params["turn"]),
            }),
            "item/started" | "item/completed" => project_message_lifecycle(method, &params),
            "item/agentMessage/delta" => json!({
                "threadId": params["threadId"],
                "turnId": params["turnId"],
                "itemId": params["itemId"],
                "delta": params["delta"],
            }),
            // Correlation already checked the closed numeric usage shape.
            THREAD_TOKEN_USAGE_UPDATED => params,
            _ => return Err(ProviderError::Rejected),
        };
        Ok(AiCodexAppServerInbound::Notification {
            method: method.to_owned(),
            params,
        })
    }

    /// Validates an item's optional nested timing and binds its completion to the
    /// start time observed for the same item. See [`validate_item_timing`].
    fn bind_item_timing(
        &mut self,
        method: &str,
        item_id: &str,
        item: &serde_json::Map<String, Value>,
    ) -> Result<(), ProviderError> {
        let started_at = validate_item_timing(method, item)?;
        if method == "item/started" {
            if let Some(started_at) = started_at {
                self.started_item_timings
                    .insert(item_id.to_owned(), started_at);
            }
        } else if self.started_item_timings.remove(item_id) != started_at {
            return Err(ProviderError::Rejected);
        }
        Ok(())
    }

    fn ignore_read_state_notification(
        &mut self,
        frame: &[u8],
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        // Exact literal matching bounds and sanitizes the only logged method:
        // peer-provided names and params never reach tracing or stored state.
        if frame.len() > 8 * 1024
            || !self.initialization_complete
            || self.thread_lifecycle_phase != ThreadLifecyclePhase::Complete
            || self.deleting_thread_id.is_some()
            || self.thread_absence_scan.is_some()
            || self.pending.values().any(|method| {
                matches!(
                    method,
                    ClientMethod::TurnInterrupt
                        | ClientMethod::ThreadDelete
                        | ClientMethod::ThreadList
                )
            })
            || self.ignored_notification_count >= 32
        {
            return Err(ProviderError::Rejected);
        }
        // Decode the original bytes into a closed typed envelope too: going
        // through Value alone would erase duplicate keys inside params.
        let envelope: ReadStateChangedEnvelope =
            serde_json::from_slice(frame).map_err(|_| ProviderError::Rejected)?;
        let params = envelope.params;
        if !valid_reference(&params.thread_id)
            || self.active_thread_id.as_deref() != Some(params.thread_id.as_str())
            || !valid_reference(&params.read_state.revision)
            || matches!(&params.read_state.first_unread,
                Some(UnreadPosition::Turn { turn_id }) if !valid_reference(turn_id))
        {
            return Err(ProviderError::Rejected);
        }
        self.ignored_notification_count += 1;
        tracing::warn!(
            method = "thread/readState/changed",
            "ignored Codex notification"
        );
        Ok(AiCodexAppServerInbound::IgnoredNotification)
    }

    fn accept_dynamic_tool_lifecycle(
        &mut self,
        method: &str,
        params: &Value,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        if self.dynamic_tools.is_empty() {
            return Err(ProviderError::Rejected);
        }
        let params = params.as_object().ok_or(ProviderError::Rejected)?;
        let timestamp_key = if method == "item/started" {
            "startedAtMs"
        } else {
            "completedAtMs"
        };
        if params.keys().any(|key| {
            !matches!(key.as_str(), "item" | "threadId" | "turnId") && key != timestamp_key
        }) || params.get(timestamp_key).and_then(Value::as_i64).is_none()
        {
            return Err(ProviderError::Rejected);
        }
        let thread_id = params
            .get("threadId")
            .and_then(Value::as_str)
            .filter(|value| valid_reference(value))
            .ok_or(ProviderError::Rejected)?;
        let turn_id = params
            .get("turnId")
            .and_then(Value::as_str)
            .filter(|value| valid_reference(value))
            .ok_or(ProviderError::Rejected)?;
        self.validate_active_turn(thread_id, turn_id)?;
        let item = params
            .get("item")
            .and_then(Value::as_object)
            .ok_or(ProviderError::Rejected)?;
        if item.keys().any(|key| {
            !matches!(
                key.as_str(),
                "arguments"
                    | "completedAtMs"
                    | "contentItems"
                    | "durationMs"
                    | "id"
                    | "namespace"
                    | "startedAtMs"
                    | "status"
                    | "success"
                    | "tool"
                    | "type"
            )
        }) || item.get("type").and_then(Value::as_str) != Some("dynamicToolCall")
            || item.get("namespace").is_some_and(|value| !value.is_null())
        {
            return Err(ProviderError::Rejected);
        }
        let call_id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|value| valid_reference(value))
            .ok_or(ProviderError::Rejected)?;
        self.bind_item_timing(method, call_id, item)?;
        let provider_name = item
            .get("tool")
            .and_then(Value::as_str)
            .ok_or(ProviderError::Rejected)?;
        self.dynamic_tools
            .get(provider_name)
            .ok_or(ProviderError::Rejected)?;
        // Lifecycle metadata is not an execution request. Schema-invalid model
        // arguments are routed by item/tool/call to durable rejection instead
        // of killing the provider turn before it can receive a correction.
        item.get("arguments").ok_or(ProviderError::Rejected)?;
        let completed = method == "item/completed";
        if completed {
            if item.get("status").and_then(Value::as_str) != Some("completed")
                || item.get("success").and_then(Value::as_bool) != Some(true)
                || self.started_dynamic_calls.get(call_id).map(String::as_str)
                    != Some(provider_name)
                || self.responded_dynamic_calls.remove(call_id).as_deref() != Some(provider_name)
            {
                return Err(ProviderError::Rejected);
            }
            self.started_dynamic_calls.remove(call_id);
        } else if item.get("status").and_then(Value::as_str) != Some("inProgress")
            || item.get("success").is_some_and(|value| !value.is_null())
            || item
                .get("contentItems")
                .is_some_and(|value| !value.is_null())
            || self
                .started_dynamic_calls
                .insert(call_id.to_owned(), provider_name.to_owned())
                .is_some()
        {
            return Err(ProviderError::Rejected);
        }
        let _ = thread_id;
        Ok(AiCodexAppServerInbound::DynamicToolLifecycle {
            turn_id: turn_id.to_owned(),
            call_id: call_id.to_owned(),
            provider_name: provider_name.to_owned(),
            completed,
        })
    }

    // Codex 0.156.1 SleepThreadItem is display-only metadata for interruptible
    // clock.sleep. Admitting this notification neither invokes a tool nor grants
    // execution authority. The process guard still owns the unchanged absolute
    // turn deadline and interruption; durationMs never creates a host-side wait.
    fn accept_sleep_lifecycle(
        &mut self,
        method: &str,
        params: &Value,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        self.validate_active_turn(
            direct_reference(params, "threadId")?,
            direct_reference(params, "turnId")?,
        )?;
        let object = params.as_object().ok_or(ProviderError::Rejected)?;
        let completed = method == "item/completed";
        let timestamp = if completed {
            "completedAtMs"
        } else {
            "startedAtMs"
        };
        if object
            .keys()
            .any(|key| !matches!(key.as_str(), "item" | "threadId" | "turnId") && key != timestamp)
            || object
                .get(timestamp)
                .and_then(Value::as_i64)
                .is_none_or(|value| value <= 0)
        {
            return Err(ProviderError::Rejected);
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields, rename_all = "camelCase")]
        struct SleepItem {
            id: String,
            #[serde(rename = "type")]
            kind: SleepKind,
            #[serde(rename = "durationMs")]
            _duration_ms: u64,
            // Validated below by `bind_item_timing`, which also reads absence.
            #[serde(default, rename = "startedAtMs")]
            _started_at_ms: Option<Value>,
            #[serde(default, rename = "completedAtMs")]
            _completed_at_ms: Option<Value>,
        }
        #[derive(Deserialize)]
        enum SleepKind {
            #[serde(rename = "sleep")]
            Sleep,
        }
        let item: SleepItem =
            serde_json::from_value(object.get("item").cloned().ok_or(ProviderError::Rejected)?)
                .map_err(|_| ProviderError::Rejected)?;
        let SleepKind::Sleep = item.kind;
        if !valid_reference(&item.id) {
            return Err(ProviderError::Rejected);
        }
        self.bind_item_timing(
            method,
            &item.id,
            object
                .get("item")
                .and_then(Value::as_object)
                .ok_or(ProviderError::Rejected)?,
        )?;
        // Reuse exact turn/item identity and shared lifecycle flood accounting.
        self.accept_notification_binding(method, params)?;
        Ok(AiCodexAppServerInbound::Notification {
            method: method.to_owned(),
            params: params.clone(),
        })
    }

    fn accept_empty_reasoning_lifecycle(
        &mut self,
        method: &str,
        params: &Value,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        self.validate_active_turn(
            direct_reference(params, "threadId")?,
            direct_reference(params, "turnId")?,
        )?;
        let params = params.as_object().ok_or(ProviderError::Rejected)?;
        let timestamp_key = if method == "item/started" {
            "startedAtMs"
        } else {
            "completedAtMs"
        };
        if params.keys().any(|key| {
            !matches!(key.as_str(), "item" | "threadId" | "turnId") && key != timestamp_key
        }) || params
            .get(timestamp_key)
            .and_then(Value::as_i64)
            .is_none_or(|timestamp| timestamp <= 0)
        {
            return Err(ProviderError::Rejected);
        }
        let item = params
            .get("item")
            .and_then(Value::as_object)
            .ok_or(ProviderError::Rejected)?;
        if item.keys().any(|key| {
            !matches!(
                key.as_str(),
                "completedAtMs" | "content" | "id" | "startedAtMs" | "summary" | "type"
            )
        }) || item.get("type").and_then(Value::as_str) != Some("reasoning")
            || item
                .get("content")
                .is_some_and(|content| content.as_array().is_none_or(|content| !content.is_empty()))
            || item
                .get("summary")
                .is_some_and(|summary| summary.as_array().is_none_or(|summary| !summary.is_empty()))
        {
            return Err(ProviderError::Rejected);
        }
        let item_id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|item_id| valid_reference(item_id))
            .ok_or(ProviderError::Rejected)?;
        self.bind_item_timing(method, item_id, item)?;
        let completed = method == "item/completed";
        if completed {
            if self.started_items.remove(item_id).as_deref() != Some("reasoning")
                || self
                    .completed_items
                    .insert(item_id.to_owned(), "reasoning".to_owned())
                    .is_some()
            {
                return Err(ProviderError::Rejected);
            }
        } else if self.completed_items.contains_key(item_id)
            || self.accepted_item_lifecycle_starts >= MAXIMUM_TEXT_BLOCKS
            || self
                .started_items
                .insert(item_id.to_owned(), "reasoning".to_owned())
                .is_some()
        {
            return Err(ProviderError::Rejected);
        } else {
            self.accepted_item_lifecycle_starts += 1;
        }
        Ok(AiCodexAppServerInbound::ReasoningLifecycle { completed })
    }

    fn accept_web_search_lifecycle(
        &mut self,
        method: &str,
        params: &Value,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        self.validate_active_turn(
            direct_reference(params, "threadId")?,
            direct_reference(params, "turnId")?,
        )?;
        let turn_id = direct_reference(params, "turnId")?.to_owned();
        let params = params.as_object().ok_or(ProviderError::Rejected)?;
        let timestamp_key = if method == "item/started" {
            "startedAtMs"
        } else {
            "completedAtMs"
        };
        if params.keys().any(|key| {
            !matches!(key.as_str(), "item" | "threadId" | "turnId") && key != timestamp_key
        }) || params
            .get(timestamp_key)
            .and_then(Value::as_i64)
            .is_none_or(|timestamp| timestamp <= 0)
        {
            return Err(ProviderError::Rejected);
        }
        let item = params
            .get("item")
            .and_then(Value::as_object)
            .ok_or(ProviderError::Rejected)?;
        if item.keys().any(|key| {
            !matches!(
                key.as_str(),
                "action" | "completedAtMs" | "id" | "query" | "results" | "startedAtMs" | "type"
            )
        }) || item.get("type").and_then(Value::as_str) != Some("webSearch")
        {
            return Err(ProviderError::Rejected);
        }
        let call_id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|value| valid_reference(value))
            .ok_or(ProviderError::Rejected)?
            .to_owned();
        self.bind_item_timing(method, &call_id, item)?;
        let completed = method == "item/completed";
        if !completed {
            let maximum_calls = self
                .active_web_search_maximum_calls
                .ok_or(ProviderError::Rejected)?;
            if item.get("action").is_some_and(|value| !value.is_null())
                || item.get("query").and_then(Value::as_str) != Some("")
                || item.get("results").is_some_and(|value| !value.is_null())
                || self.started_web_search_calls >= maximum_calls
                || self.completed_items.contains_key(&call_id)
                || self.accepted_item_lifecycle_starts >= MAXIMUM_TEXT_BLOCKS
                || self
                    .started_items
                    .insert(call_id.clone(), "webSearch".to_owned())
                    .is_some()
            {
                return Err(ProviderError::Rejected);
            }
            self.started_web_search_calls += 1;
            self.accepted_item_lifecycle_starts += 1;
            return Ok(AiCodexAppServerInbound::WebSearchLifecycle {
                turn_id,
                call_id,
                action: None,
                query: None,
                results: Vec::new(),
                completed: false,
            });
        }
        if self.started_items.remove(&call_id).as_deref() != Some("webSearch")
            || self
                .completed_items
                .insert(call_id.clone(), "webSearch".to_owned())
                .is_some()
        {
            return Err(ProviderError::Rejected);
        }
        let query = item
            .get("query")
            .and_then(Value::as_str)
            .filter(|query| query.len() <= MAXIMUM_WEB_SEARCH_FIELD_BYTES && !query.contains('\0'))
            .ok_or(ProviderError::Rejected)?
            .to_owned();
        let domain_policy = self
            .thread_web_search_domain_policy
            .as_ref()
            .ok_or(ProviderError::Rejected)?;
        let action = parse_web_search_action(item.get("action"), &query, domain_policy)?;
        let results = parse_web_search_results(item.get("results"), domain_policy)?;
        Ok(AiCodexAppServerInbound::WebSearchLifecycle {
            turn_id,
            call_id,
            action,
            query: Some(query),
            results,
            completed: true,
        })
    }

    fn accept_retained_usage_snapshot(
        &mut self,
        params: &Value,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        let usage = validate_thread_token_usage(params)?;
        if !self.initialization_complete
            || self.retained_usage_snapshot_observed
            || self.thread_lifecycle_operation != Some(ThreadLifecycleOperation::Resume)
            || self.active_thread_id.as_deref() != Some(usage.thread_id.as_str())
            || self.pending_turn_thread_id.is_some()
            || self.active_turn_id.is_some()
            || !matches!(
                self.thread_lifecycle_phase,
                ThreadLifecyclePhase::AwaitingResponseAndStarted
                    | ThreadLifecyclePhase::AwaitingResponse
                    | ThreadLifecyclePhase::AwaitingStarted
                    | ThreadLifecyclePhase::Complete
            )
        {
            return Err(ProviderError::Rejected);
        }
        self.retained_usage_snapshot_observed = true;
        if self.thread_lifecycle_phase == ThreadLifecyclePhase::AwaitingStarted
            && self.thread_lifecycle_operation == Some(ThreadLifecycleOperation::Resume)
        {
            self.thread_lifecycle_phase = ThreadLifecyclePhase::Complete;
        }
        Ok(AiCodexAppServerInbound::RetainedResumeUsageSnapshot)
    }

    fn accept_correlated_response(
        &mut self,
        method: ClientMethod,
        result: &Value,
    ) -> Result<Option<AiCodexAppServerInbound>, ProviderError> {
        match method {
            ClientMethod::ThreadStart | ClientMethod::ThreadResume => {
                let thread_id = nested_reference(result, "thread", "id")?;
                if !matches!(
                    self.thread_lifecycle_phase,
                    ThreadLifecyclePhase::AwaitingResponseAndStarted
                        | ThreadLifecyclePhase::AwaitingResponse
                ) || self
                    .active_thread_id
                    .as_deref()
                    .is_some_and(|expected| expected != thread_id)
                    || self
                        .pending_start_warning_thread_id
                        .as_deref()
                        .is_some_and(|expected| expected != thread_id)
                {
                    return Err(ProviderError::Rejected);
                }
                self.active_thread_id = Some(thread_id.to_owned());
                self.pending_start_warning_thread_id = None;
                self.thread_lifecycle_phase = match self.thread_lifecycle_phase {
                    ThreadLifecyclePhase::AwaitingResponseAndStarted => {
                        if self.thread_lifecycle_operation == Some(ThreadLifecycleOperation::Resume)
                            && self.retained_usage_snapshot_observed
                        {
                            ThreadLifecyclePhase::Complete
                        } else {
                            ThreadLifecyclePhase::AwaitingStarted
                        }
                    }
                    ThreadLifecyclePhase::AwaitingResponse => {
                        self.thread_lifecycle_operation = None;
                        ThreadLifecyclePhase::Complete
                    }
                    _ => return Err(ProviderError::Rejected),
                };
            }
            ClientMethod::TurnStart => {
                let turn_id = nested_reference(result, "turn", "id")?;
                if self.turn_response_observed
                    || self.pending_turn_thread_id.as_deref() != self.active_thread_id.as_deref()
                    || self
                        .active_turn_id
                        .as_deref()
                        .is_some_and(|expected| expected != turn_id)
                {
                    return Err(ProviderError::Rejected);
                }
                self.active_turn_id = Some(turn_id.to_owned());
                self.turn_response_observed = true;
            }
            ClientMethod::Initialize => {
                self.initialization_complete = true;
            }
            ClientMethod::ThreadDelete => {
                let deleting_thread_id = self
                    .deleting_thread_id
                    .as_deref()
                    .ok_or(ProviderError::Rejected)?;
                if !result.as_object().is_some_and(serde_json::Map::is_empty)
                    || self
                        .active_thread_id
                        .as_deref()
                        .is_some_and(|thread_id| thread_id != deleting_thread_id)
                    || self.pending_turn_thread_id.is_some()
                    || self.active_turn_id.is_some()
                {
                    return Err(ProviderError::Rejected);
                }
                self.active_thread_id = None;
                self.retained_model = None;
                self.retained_reasoning_effort = None;
                self.retained_bootstrap_fingerprint = None;
                self.thread_web_search_domain_policy = None;
                self.thread_web_search_maximum_calls = None;
                self.active_web_search_maximum_calls = None;
                self.started_web_search_calls = 0;
                self.dynamic_tools.clear();
                self.dynamic_tool_projection_fingerprints.clear();
                self.deleting_thread_id = None;
                self.thread_lifecycle_operation = None;
                self.thread_lifecycle_phase = ThreadLifecyclePhase::Deleted;
            }
            ClientMethod::ThreadList => {
                return self.accept_thread_absence_scan_page(result).map(Some);
            }
            ClientMethod::TurnInterrupt => {}
        }
        Ok(None)
    }

    fn accept_thread_absence_scan_page(
        &mut self,
        result: &Value,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        let object = result.as_object().ok_or(ProviderError::Rejected)?;
        if object.keys().any(|key| {
            !matches!(
                key.as_str(),
                "backwardsCursor" | "data" | "nextCursor" | "readStates"
            )
        }) {
            return Err(ProviderError::Rejected);
        }
        validate_optional_reference(object.get("backwardsCursor"))?;
        let next_cursor = validate_optional_reference(object.get("nextCursor"))?;
        let data = object
            .get("data")
            .and_then(Value::as_array)
            .filter(|data| data.len() <= THREAD_STATE_INDEX_PAGE_SIZE)
            .ok_or(ProviderError::Rejected)?;
        if data.is_empty() && next_cursor.is_some() {
            return Err(ProviderError::Rejected);
        }

        let target_fingerprint = self
            .thread_absence_scan
            .as_ref()
            .filter(|scan| scan.awaiting_response)
            .map(|scan| scan.target_fingerprint.as_str())
            .ok_or(ProviderError::Rejected)?;
        // Real 0.165.0 and 0.166.0 pages carry per-thread read markers the generated
        // schema omits. Only the identities are read; the markers are discarded. A
        // marker naming the target counts as present, so it can never prove absence.
        let mut target_present = false;
        if let Some(read_states) = object.get("readStates") {
            let read_states = read_states
                .as_object()
                .filter(|read_states| read_states.len() <= THREAD_STATE_INDEX_PAGE_SIZE)
                .ok_or(ProviderError::Rejected)?;
            for (thread_id, read_state) in read_states {
                if !valid_reference(thread_id) || !read_state.is_object() {
                    return Err(ProviderError::Rejected);
                }
                target_present |= opaque_reference_fingerprint(thread_id) == target_fingerprint;
            }
        }
        for thread in data {
            let thread = thread.as_object().ok_or(ProviderError::Rejected)?;
            let thread_id = thread
                .get("id")
                .and_then(Value::as_str)
                .filter(|thread_id| valid_reference(thread_id))
                .ok_or(ProviderError::Rejected)?;
            if thread
                .get("turns")
                .and_then(Value::as_array)
                .is_none_or(|turns| !turns.is_empty())
            {
                return Err(ProviderError::Rejected);
            }
            target_present |= opaque_reference_fingerprint(thread_id) == target_fingerprint;
        }

        let scan = self
            .thread_absence_scan
            .as_mut()
            .ok_or(ProviderError::Rejected)?;
        scan.awaiting_response = false;
        scan.records = scan
            .records
            .checked_add(data.len())
            .filter(|records| *records <= MAXIMUM_THREAD_STATE_INDEX_RECORDS)
            .ok_or(ProviderError::Rejected)?;
        if target_present {
            self.thread_absence_scan = None;
            return Ok(AiCodexAppServerInbound::ThreadAbsenceTargetPresent);
        }
        if let Some(next_cursor) = next_cursor {
            scan.next_cursor = Some(next_cursor);
            return Ok(AiCodexAppServerInbound::ThreadAbsenceScanContinue);
        }
        if !scan.archived {
            scan.archived = true;
            scan.next_cursor = None;
            scan.seen_cursor_fingerprints.clear();
            return Ok(AiCodexAppServerInbound::ThreadAbsenceScanContinue);
        }
        self.thread_absence_scan = None;
        Ok(AiCodexAppServerInbound::ThreadAbsenceConfirmed)
    }

    fn accept_disabled_remote_control_status(
        &mut self,
        notification: CodexAppServerNotificationEnvelope,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        let params: DisabledRemoteControlStatusParams =
            serde_json::from_value(notification.params).map_err(|_| ProviderError::Rejected)?;
        if notification.method != REMOTE_CONTROL_STATUS_CHANGED
            || !valid_identifier(&params.server_name)
            || !valid_identifier(&params.installation_id)
            || !self.initialization_complete
            || self.remote_control_disabled_observed
            || matches!(
                self.thread_lifecycle_phase,
                ThreadLifecyclePhase::AwaitingStarted
                    | ThreadLifecyclePhase::Complete
                    | ThreadLifecyclePhase::Deleted
            )
            || self.pending_turn_thread_id.is_some()
            || self.active_turn_id.is_some()
        {
            return Err(ProviderError::Rejected);
        }
        self.remote_control_disabled_observed = true;
        Ok(AiCodexAppServerInbound::RemoteControlDisabled)
    }

    fn accept_deprecation_notice(
        &mut self,
        notification: CodexAppServerNotificationEnvelope,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        // Codex 0.154 emits this unthreaded schema-defined notice before the
        // thread/resume response. Correlate it to that sole outstanding RPC;
        // it is never evidence that resume succeeded or any capability exists.
        let params: DeprecationNoticeParams =
            serde_json::from_value(notification.params).map_err(|_| ProviderError::Rejected)?;
        let details = params.details.as_deref().unwrap_or_default();
        let message_bytes = params
            .summary
            .len()
            .checked_add(details.len())
            .ok_or(ProviderError::Rejected)?;
        let next_bytes = self
            .runtime_warning_bytes
            .checked_add(message_bytes)
            .ok_or(ProviderError::Rejected)?;
        if notification.method != DEPRECATION_NOTICE
            || !self.initialization_complete
            || self.thread_lifecycle_operation != Some(ThreadLifecycleOperation::Resume)
            || !matches!(
                self.thread_lifecycle_phase,
                ThreadLifecyclePhase::AwaitingResponseAndStarted
                    | ThreadLifecyclePhase::AwaitingResponse
            )
            || self.pending.len() != 1
            || !self
                .pending
                .values()
                .any(|method| *method == ClientMethod::ThreadResume)
            || self.active_thread_id.is_none()
            || self.pending_turn_thread_id.is_some()
            || self.active_turn_id.is_some()
            || self.deleting_thread_id.is_some()
            || self.thread_absence_scan.is_some()
            || params.summary.trim().is_empty()
            || params.summary.chars().any(char::is_control)
            || details
                .chars()
                .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
            || message_bytes > MAXIMUM_RUNTIME_WARNING_MESSAGE_BYTES
            || self.runtime_warning_count >= MAXIMUM_RUNTIME_WARNINGS_PER_WINDOW
            || next_bytes > MAXIMUM_RUNTIME_WARNING_BYTES_PER_WINDOW
        {
            return Err(ProviderError::Rejected);
        }
        self.runtime_warning_count += 1;
        self.runtime_warning_bytes = next_bytes;
        Ok(AiCodexAppServerInbound::RuntimeWarning)
    }

    fn accept_runtime_warning(
        &mut self,
        notification: CodexAppServerNotificationEnvelope,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        let params: RuntimeWarningParams =
            serde_json::from_value(notification.params).map_err(|_| ProviderError::Rejected)?;
        let active_thread_id = self.active_thread_id.as_deref();
        let message_bytes = params.message.len();
        let next_bytes = self
            .runtime_warning_bytes
            .checked_add(message_bytes)
            .ok_or(ProviderError::Rejected)?;
        let pending_resume_response = self
            .pending
            .values()
            .any(|method| *method == ClientMethod::ThreadResume);
        let resume_correlated = self.thread_lifecycle_operation
            == Some(ThreadLifecycleOperation::Resume)
            && active_thread_id.is_some()
            && self.pending_turn_thread_id.is_none()
            && self.active_turn_id.is_none()
            && match self.thread_lifecycle_phase {
                ThreadLifecyclePhase::AwaitingResponseAndStarted
                | ThreadLifecyclePhase::AwaitingResponse => {
                    pending_resume_response && self.pending.len() == 1
                }
                ThreadLifecyclePhase::AwaitingStarted => self.pending.is_empty(),
                ThreadLifecyclePhase::Complete => {
                    self.retained_usage_snapshot_observed && self.pending.is_empty()
                }
                ThreadLifecyclePhase::Ready | ThreadLifecyclePhase::Deleted => false,
            };
        // A schema-defined warning may precede the first thread/start response.
        // A thread target preceding the first binding is staged against the sole
        // outstanding start RPC. The response and started notification must
        // subsequently bind that exact ID; the warning grants no active thread.
        let start_correlated = self.thread_lifecycle_operation
            == Some(ThreadLifecycleOperation::Start)
            && self.pending_turn_thread_id.is_none()
            && self.active_turn_id.is_none()
            && match self.thread_lifecycle_phase {
                ThreadLifecyclePhase::AwaitingResponseAndStarted
                | ThreadLifecyclePhase::AwaitingResponse => {
                    self.pending.len() == 1
                        && self
                            .pending
                            .values()
                            .any(|method| *method == ClientMethod::ThreadStart)
                }
                ThreadLifecyclePhase::AwaitingStarted => self.pending.is_empty(),
                ThreadLifecyclePhase::Ready
                | ThreadLifecyclePhase::Complete
                | ThreadLifecyclePhase::Deleted => false,
            };
        let turn_correlated = active_thread_id.is_some()
            && self.thread_lifecycle_phase == ThreadLifecyclePhase::Complete
            && self.pending_turn_thread_id.as_deref() == active_thread_id
            && (self
                .pending
                .values()
                .any(|method| *method == ClientMethod::TurnStart)
                || self.turn_response_observed
                || self.turn_started_observed);
        if notification.method != RUNTIME_WARNING
            || !self.initialization_complete
            || self.deleting_thread_id.is_some()
            || self.thread_absence_scan.is_some()
            || (!start_correlated && !resume_correlated && !turn_correlated)
            || params.thread_id.as_deref().is_some_and(|thread_id| {
                !valid_reference(thread_id)
                    || match active_thread_id {
                        Some(expected) => thread_id != expected,
                        None => {
                            !start_correlated
                                || self
                                    .pending_start_warning_thread_id
                                    .as_deref()
                                    .is_some_and(|expected| thread_id != expected)
                        }
                    }
            })
            || params.message.trim().is_empty()
            || message_bytes > MAXIMUM_RUNTIME_WARNING_MESSAGE_BYTES
            || params.message.chars().any(char::is_control)
            || self.runtime_warning_count >= MAXIMUM_RUNTIME_WARNINGS_PER_WINDOW
            || next_bytes > MAXIMUM_RUNTIME_WARNING_BYTES_PER_WINDOW
        {
            return Err(ProviderError::Rejected);
        }
        if start_correlated && active_thread_id.is_none() && params.thread_id.is_some() {
            self.pending_start_warning_thread_id = params.thread_id;
        }
        self.runtime_warning_count += 1;
        self.runtime_warning_bytes = next_bytes;
        Ok(AiCodexAppServerInbound::RuntimeWarning)
    }

    fn accept_notification_binding(
        &mut self,
        method: &str,
        params: &Value,
    ) -> Result<(), ProviderError> {
        match method {
            "thread/started" => {
                let thread_id = nested_reference(params, "thread", "id")?;
                let optional_late_resume_started = self.thread_lifecycle_phase
                    == ThreadLifecyclePhase::Complete
                    && self.thread_lifecycle_operation == Some(ThreadLifecycleOperation::Resume)
                    && self.retained_usage_snapshot_observed;
                if !self.initialization_complete
                    || (!optional_late_resume_started
                        && !matches!(
                            self.thread_lifecycle_phase,
                            ThreadLifecyclePhase::AwaitingResponseAndStarted
                                | ThreadLifecyclePhase::AwaitingStarted
                        ))
                    || self.pending_turn_thread_id.is_some()
                    || self.active_turn_id.is_some()
                    || self
                        .pending
                        .values()
                        .any(|method| *method == ClientMethod::ThreadDelete)
                    || (!optional_late_resume_started
                        && self.thread_lifecycle_phase
                            == ThreadLifecyclePhase::AwaitingResponseAndStarted
                        && !self.pending.values().any(|method| {
                            matches!(
                                method,
                                ClientMethod::ThreadStart | ClientMethod::ThreadResume
                            )
                        }))
                    || self
                        .active_thread_id
                        .as_deref()
                        .is_some_and(|expected| expected != thread_id)
                    || self
                        .pending_start_warning_thread_id
                        .as_deref()
                        .is_some_and(|expected| expected != thread_id)
                {
                    return Err(ProviderError::Rejected);
                }
                self.active_thread_id = Some(thread_id.to_owned());
                self.pending_start_warning_thread_id = None;
                if optional_late_resume_started {
                    self.thread_lifecycle_operation = None;
                    return Ok(());
                }
                self.thread_lifecycle_phase = match self.thread_lifecycle_phase {
                    ThreadLifecyclePhase::AwaitingResponseAndStarted => {
                        ThreadLifecyclePhase::AwaitingResponse
                    }
                    ThreadLifecyclePhase::AwaitingStarted => {
                        self.thread_lifecycle_operation = None;
                        ThreadLifecyclePhase::Complete
                    }
                    _ => return Err(ProviderError::Rejected),
                };
            }
            "turn/started" => {
                let thread_id = direct_reference(params, "threadId")?;
                let turn_id = nested_reference(params, "turn", "id")?;
                if self.turn_started_observed
                    || self.pending_turn_thread_id.as_deref() != Some(thread_id)
                    || self.active_thread_id.as_deref() != Some(thread_id)
                    || (!self.turn_response_observed
                        && !self
                            .pending
                            .values()
                            .any(|method| *method == ClientMethod::TurnStart))
                    || self
                        .active_turn_id
                        .as_deref()
                        .is_some_and(|expected| expected != turn_id)
                {
                    return Err(ProviderError::Rejected);
                }
                self.active_turn_id = Some(turn_id.to_owned());
                self.turn_started_observed = true;
            }
            "turn/completed" => {
                let thread_id = direct_reference(params, "threadId")?;
                let turn_id = nested_reference(params, "turn", "id")?;
                if !self.turn_response_observed || !self.turn_started_observed {
                    return Err(ProviderError::Rejected);
                }
                self.validate_active_turn(thread_id, turn_id)?;
            }
            "item/started" | "item/completed" => {
                self.validate_active_turn(
                    direct_reference(params, "threadId")?,
                    direct_reference(params, "turnId")?,
                )?;
                let item = params
                    .get("item")
                    .and_then(Value::as_object)
                    .ok_or(ProviderError::Rejected)?;
                let item_id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|value| valid_reference(value))
                    .ok_or(ProviderError::Rejected)?;
                let item_type = item
                    .get("type")
                    .and_then(Value::as_str)
                    .ok_or(ProviderError::Rejected)?;
                if method == "item/started" {
                    let reopens_completed_agent_message = item_type == "agentMessage"
                        && self.completed_items.get(item_id).map(String::as_str)
                            == Some("agentMessage");
                    if self.started_items.contains_key(item_id)
                        || self.accepted_item_lifecycle_starts >= MAXIMUM_TEXT_BLOCKS
                        || (self.completed_items.contains_key(item_id)
                            && !reopens_completed_agent_message)
                    {
                        return Err(ProviderError::Rejected);
                    }
                    if reopens_completed_agent_message {
                        self.completed_items.remove(item_id);
                    }
                    self.started_items
                        .insert(item_id.to_owned(), item_type.to_owned());
                    self.accepted_item_lifecycle_starts += 1;
                } else {
                    if self.started_items.get(item_id).map(String::as_str) != Some(item_type)
                        || self.completed_items.contains_key(item_id)
                    {
                        return Err(ProviderError::Rejected);
                    }
                    self.completed_items
                        .insert(item_id.to_owned(), item_type.to_owned());
                    self.started_items.remove(item_id);
                }
            }
            "item/agentMessage/delta" => {
                self.validate_active_turn(
                    direct_reference(params, "threadId")?,
                    direct_reference(params, "turnId")?,
                )?;
                let item_id = direct_reference(params, "itemId")?;
                if self.started_items.get(item_id).map(String::as_str) != Some("agentMessage") {
                    return Err(ProviderError::Rejected);
                }
            }
            THREAD_TOKEN_USAGE_UPDATED => {
                let usage = validate_thread_token_usage(params)?;
                self.validate_active_turn(&usage.thread_id, &usage.turn_id)?;
            }
            _ => return Err(ProviderError::Rejected),
        }
        Ok(())
    }

    fn validate_active_turn(&self, thread_id: &str, turn_id: &str) -> Result<(), ProviderError> {
        if self.active_thread_id.as_deref() != Some(thread_id)
            || self.active_turn_id.as_deref() != Some(turn_id)
            || self.thread_lifecycle_phase != ThreadLifecyclePhase::Complete
            || !self.turn_started_observed
        {
            return Err(ProviderError::Rejected);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CodexAppServerNotificationEnvelope {
    method: String,
    params: Value,
    #[serde(default, rename = "emittedAtMs")]
    emitted_at_ms: OptionalNotificationTimestamp,
}

impl CodexAppServerNotificationEnvelope {
    fn validate(&self) -> Result<(), ProviderError> {
        if self
            .emitted_at_ms
            .0
            .is_some_and(|emitted_at_ms| emitted_at_ms <= 0)
            || !self.params.is_object()
        {
            return Err(ProviderError::Rejected);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadStateChangedEnvelope {
    #[serde(rename = "method")]
    _method: String,
    params: ReadStateChangedParams,
    #[serde(default, rename = "emittedAtMs")]
    _emitted_at_ms: OptionalNotificationTimestamp,
}

// Closed projection of the identical 0.165.0/0.166.0 read-marker schemas.
// References are display metadata, never lifecycle or execution evidence.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ReadStateChangedParams {
    thread_id: String,
    read_state: ReadState,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ReadState {
    revision: String,
    first_unread: Option<UnreadPosition>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, tag = "type", rename_all = "camelCase")]
enum UnreadPosition {
    ThreadStart {},
    Turn {
        #[serde(rename = "turnId")]
        turn_id: String,
    },
}

#[derive(Default)]
struct OptionalNotificationTimestamp(Option<i64>);

impl<'de> Deserialize<'de> for OptionalNotificationTimestamp {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        i64::deserialize(deserializer).map(|value| Self(Some(value)))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct DisabledRemoteControlStatusParams {
    #[serde(rename = "status")]
    _status: DisabledRemoteControlStatus,
    server_name: String,
    installation_id: String,
    #[serde(rename = "environmentId")]
    _environment_id: (),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeprecationNoticeParams {
    summary: String,
    details: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RuntimeWarningParams {
    thread_id: Option<String>,
    message: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ThreadTokenUsageUpdatedParams {
    thread_id: String,
    turn_id: String,
    token_usage: ThreadTokenUsage,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ThreadTokenUsage {
    last: TokenUsageBreakdown,
    total: TokenUsageBreakdown,
    model_context_window: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct TokenUsageBreakdown {
    input_tokens: i64,
    cached_input_tokens: i64,
    #[serde(default)]
    cache_write_input_tokens: i64,
    output_tokens: i64,
    reasoning_output_tokens: i64,
    total_tokens: i64,
}

impl TokenUsageBreakdown {
    fn validate(&self) -> Result<(), ProviderError> {
        if [
            self.input_tokens,
            self.cached_input_tokens,
            self.cache_write_input_tokens,
            self.output_tokens,
            self.reasoning_output_tokens,
            self.total_tokens,
        ]
        .into_iter()
        .any(|value| value < 0)
        {
            return Err(ProviderError::Rejected);
        }
        Ok(())
    }
}

fn validate_thread_token_usage(
    params: &Value,
) -> Result<ThreadTokenUsageUpdatedParams, ProviderError> {
    let usage: ThreadTokenUsageUpdatedParams =
        serde_json::from_value(params.clone()).map_err(|_| ProviderError::Rejected)?;
    usage.token_usage.last.validate()?;
    usage.token_usage.total.validate()?;
    if !valid_reference(&usage.thread_id)
        || !valid_reference(&usage.turn_id)
        || usage
            .token_usage
            .model_context_window
            .is_some_and(|value| value < 0)
        || usage.token_usage.total.total_tokens < usage.token_usage.last.total_tokens
    {
        return Err(ProviderError::Rejected);
    }
    Ok(usage)
}

#[derive(Deserialize)]
enum DisabledRemoteControlStatus {
    #[serde(rename = "disabled")]
    Disabled,
}

fn direct_reference<'a>(value: &'a Value, key: &str) -> Result<&'a str, ProviderError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| valid_reference(value))
        .ok_or(ProviderError::Rejected)
}

fn validate_optional_reference(value: Option<&Value>) -> Result<Option<String>, ProviderError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if valid_reference(value) => Ok(Some(value.clone())),
        _ => Err(ProviderError::Rejected),
    }
}

fn opaque_reference_fingerprint(value: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"graphql-orm-ai/codex-app-server-opaque-reference/v1\0");
    digest.update((value.len() as u64).to_be_bytes());
    digest.update(value.as_bytes());
    hex::encode(digest.finalize())
}

fn nested_reference<'a>(
    value: &'a Value,
    object_key: &str,
    value_key: &str,
) -> Result<&'a str, ProviderError> {
    value
        .get(object_key)
        .and_then(Value::as_object)
        .and_then(|object| object.get(value_key))
        .and_then(Value::as_str)
        .filter(|value| valid_reference(value))
        .ok_or(ProviderError::Rejected)
}

fn client_method_name(method: ClientMethod) -> &'static str {
    match method {
        ClientMethod::Initialize => "initialize",
        ClientMethod::ThreadStart => "thread/start",
        ClientMethod::ThreadResume => "thread/resume",
        ClientMethod::ThreadDelete => "thread/delete",
        ClientMethod::ThreadList => "thread/list",
        ClientMethod::TurnStart => "turn/start",
        ClientMethod::TurnInterrupt => "turn/interrupt",
    }
}

fn allowed_notification(method: &str) -> bool {
    matches!(
        method,
        "thread/started"
            | "turn/started"
            | "item/started"
            | "item/completed"
            | "item/agentMessage/delta"
            | "thread/tokenUsage/updated"
            | "turn/completed"
    )
}

fn initialization_capabilities(experimental_api: bool) -> Value {
    let mut capabilities = serde_json::Map::from_iter([(
        "optOutNotificationMethods".to_owned(),
        json!(OPTED_OUT_NOTIFICATION_METHODS),
    )]);
    if experimental_api {
        capabilities.insert("experimentalApi".to_owned(), Value::Bool(true));
    }
    Value::Object(capabilities)
}

fn developer_instructions_with_web_search_limit(
    base: Option<String>,
    web_search: Option<&AiCodexAppServerWebSearchTurnConfig>,
) -> Value {
    let Some(web_search) = web_search else {
        return base.map_or(Value::Null, Value::String);
    };
    let limit = format!(
        "Hosted web search is limited to at most {} calls in each user turn. Stop searching and answer from the available evidence before reaching that limit.",
        web_search.maximum_calls()
    );
    Value::String(match base {
        Some(mut base) => {
            base.push_str("\n\n");
            base.push_str(&limit);
            base
        }
        None => limit,
    })
}

fn closed_thread_config(web_search: Option<&AiCodexAppServerWebSearchTurnConfig>) -> Value {
    let mut config = serde_json::Map::new();
    for feature in DYNAMIC_TOOLS_ONLY_DISABLED_FEATURES {
        let enabled = *feature == "standalone_web_search" && web_search.is_some();
        config.insert(format!("features.{feature}"), Value::Bool(enabled));
    }
    config.insert("tools.update_plan.enabled".to_owned(), Value::Bool(false));
    config.insert(
        "web_search".to_owned(),
        Value::String(if web_search.is_some() {
            "live".to_owned()
        } else {
            "disabled".to_owned()
        }),
    );
    if let Some(AiCodexAppServerWebSearchTurnConfig {
        domain_policy: ModelWebSearchDomainPolicy::AllowedDomains { domains },
        ..
    }) = web_search
    {
        config.insert(
            "tools.web_search.allowed_domains".to_owned(),
            json!(domains),
        );
    }
    Value::Object(config)
}

fn parse_web_search_action(
    value: Option<&Value>,
    completed_query: &str,
    domain_policy: &ModelWebSearchDomainPolicy,
) -> Result<Option<AiCodexAppServerWebSearchAction>, ProviderError> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let object = value.as_object().ok_or(ProviderError::Rejected)?;
    let action_type = object
        .get("type")
        .and_then(Value::as_str)
        .ok_or(ProviderError::Rejected)?;
    let action = match action_type {
        "search" => {
            if object
                .keys()
                .any(|key| !matches!(key.as_str(), "queries" | "query" | "type"))
            {
                return Err(ProviderError::Rejected);
            }
            let query = bounded_optional_web_search_string(object.get("query"))?;
            if query.as_deref().is_some_and(|query| {
                !query.trim().is_empty()
                    && !completed_query.trim().is_empty()
                    && query != completed_query
            }) {
                return Err(ProviderError::Rejected);
            }
            let queries = match object.get("queries") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(values)) if values.len() <= 16 => values
                    .iter()
                    .map(|value| {
                        bounded_optional_web_search_string(Some(value))?
                            .filter(|value| !value.trim().is_empty())
                            .ok_or(ProviderError::Rejected)
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                _ => return Err(ProviderError::Rejected),
            };
            if completed_query.trim().is_empty()
                && query.as_deref().is_none_or(|query| query.trim().is_empty())
                && queries.is_empty()
            {
                return Err(ProviderError::Rejected);
            }
            AiCodexAppServerWebSearchAction::Search { query, queries }
        }
        "openPage" => {
            if object
                .keys()
                .any(|key| !matches!(key.as_str(), "type" | "url"))
            {
                return Err(ProviderError::Rejected);
            }
            AiCodexAppServerWebSearchAction::OpenPage {
                url: validate_optional_web_search_url(object.get("url"), domain_policy)?,
            }
        }
        "findInPage" => {
            if object
                .keys()
                .any(|key| !matches!(key.as_str(), "pattern" | "type" | "url"))
            {
                return Err(ProviderError::Rejected);
            }
            AiCodexAppServerWebSearchAction::FindInPage {
                url: validate_optional_web_search_url(object.get("url"), domain_policy)?,
                pattern: bounded_optional_web_search_string(object.get("pattern"))?,
            }
        }
        "other" if object.len() == 1 => AiCodexAppServerWebSearchAction::Other,
        _ => return Err(ProviderError::Rejected),
    };
    Ok(Some(action))
}

fn bounded_optional_web_search_string(
    value: Option<&Value>,
) -> Result<Option<String>, ProviderError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value))
            if value.len() <= MAXIMUM_WEB_SEARCH_FIELD_BYTES && !value.contains('\0') =>
        {
            Ok(Some(value.clone()))
        }
        _ => Err(ProviderError::Rejected),
    }
}

fn validate_optional_web_search_url(
    value: Option<&Value>,
    domain_policy: &ModelWebSearchDomainPolicy,
) -> Result<Option<String>, ProviderError> {
    let Some(value) = bounded_optional_web_search_string(value)? else {
        return Ok(None);
    };
    validate_observed_web_search_url(&value, None, domain_policy)?;
    Ok(Some(value))
}

fn parse_web_search_results(
    value: Option<&Value>,
    domain_policy: &ModelWebSearchDomainPolicy,
) -> Result<Vec<AiCodexAppServerWebSearchResult>, ProviderError> {
    let values = match value {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(values)) if values.len() <= MAXIMUM_WEB_SEARCH_RESULTS_PER_CALL => values,
        _ => return Err(ProviderError::Rejected),
    };
    // Codex deliberately keeps this array opaque at the app-server boundary
    // so result fields and result kinds can evolve independently. Bound the
    // complete wire payload before selecting the stable metadata subset that
    // this adapter is prepared to expose.
    if serde_json::to_vec(values)
        .map_err(|_| ProviderError::Rejected)?
        .len()
        > MAXIMUM_WEB_SEARCH_RESULT_BYTES_PER_CALL
    {
        return Err(ProviderError::Rejected);
    }
    let mut results = Vec::new();
    for value in values {
        let Some(object) = value.as_object() else {
            continue;
        };
        // Unknown opaque entries remain available to the provider's own model
        // context but never become trusted or typed host metadata.
        if object.get("type").and_then(Value::as_str) != Some("text_result") {
            continue;
        }
        let bounded = |key: &str| {
            object.get(key).and_then(Value::as_str).filter(|value| {
                value.len() <= MAXIMUM_WEB_SEARCH_FIELD_BYTES && !value.contains('\0')
            })
        };
        let domain = bounded("domain");
        if let Some(domain) = domain
            && (domain != domain.to_ascii_lowercase()
                || !crate::provider::valid_web_domain(domain)
                || !web_search_domain_allowed(domain, domain_policy))
        {
            return Err(ProviderError::Rejected);
        }
        let url = bounded("url");
        if let Some(url) = url {
            validate_observed_web_search_url(url, domain, domain_policy)?;
        }
        // Codex keeps result records opaque and may emit a partial text result
        // for a completed attempt that found no retrievable page. Such a
        // record remains available to the provider's own model context, but
        // it is not promoted to trusted host metadata. Present domain/URL
        // fields were still policy-checked above.
        let (Some(domain), Some(url), Some(title), Some(snippet), Some(reference_id)) = (
            domain,
            url,
            bounded("title"),
            bounded("snippet"),
            bounded("ref_id"),
        ) else {
            continue;
        };
        if !valid_reference(reference_id) {
            return Err(ProviderError::Rejected);
        }
        if url::Url::parse(url)
            .map_err(|_| ProviderError::Rejected)?
            .scheme()
            != "https"
        {
            continue;
        }
        results.push(AiCodexAppServerWebSearchResult {
            domain: domain.to_owned(),
            url: url.to_owned(),
            title: title.to_owned(),
            snippet: snippet.to_owned(),
            reference_id: reference_id.to_owned(),
        });
    }
    Ok(results)
}

fn validate_observed_web_search_url(
    value: &str,
    expected_domain: Option<&str>,
    domain_policy: &ModelWebSearchDomainPolicy,
) -> Result<(), ProviderError> {
    let parsed = url::Url::parse(value).map_err(|_| ProviderError::Rejected)?;
    let domain = parsed
        .host_str()
        .filter(|domain| crate::provider::valid_web_domain(domain))
        .ok_or(ProviderError::Rejected)?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || expected_domain.is_some_and(|expected| expected != domain)
        || !web_search_domain_allowed(domain, domain_policy)
    {
        return Err(ProviderError::Rejected);
    }
    Ok(())
}

fn web_search_domain_allowed(domain: &str, domain_policy: &ModelWebSearchDomainPolicy) -> bool {
    match domain_policy {
        ModelWebSearchDomainPolicy::PublicWeb => true,
        ModelWebSearchDomainPolicy::AllowedDomains { domains } => domains.iter().any(|allowed| {
            domain == allowed
                || domain
                    .strip_suffix(allowed)
                    .is_some_and(|prefix| prefix.ends_with('.'))
        }),
        ModelWebSearchDomainPolicy::BlockedDomains { .. } => false,
    }
}

/// Validates the optional nested timing Codex 0.166.0 added to lifecycle items.
///
/// Codex 0.165.0 and earlier omit both fields, and the generated 0.166.0 schema
/// still does not list them, so absence stays valid. When they are present:
///
/// - `item/started` carries a positive integer `startedAtMs`, and `completedAtMs`
///   is null or absent.
/// - `item/completed` carries both as positive integers, with `completedAtMs` no
///   earlier than `startedAtMs`.
/// - Both are at most [`MAXIMUM_ITEM_TIMING_MS`].
///
/// Returns the item's start time so the caller can require the completion to
/// report the same one the start did. The values are display metadata; admitting
/// them grants nothing and no deadline or budget reads them.
fn validate_item_timing(
    method: &str,
    item: &serde_json::Map<String, Value>,
) -> Result<Option<i64>, ProviderError> {
    let timing = |value: &Value| {
        value
            .as_i64()
            .filter(|timing| (1..=MAXIMUM_ITEM_TIMING_MS).contains(timing))
            .ok_or(ProviderError::Rejected)
    };
    match (item.get("startedAtMs"), item.get("completedAtMs")) {
        (None, None) => Ok(None),
        (Some(started_at), None | Some(Value::Null)) if method == "item/started" => {
            timing(started_at).map(Some)
        }
        (Some(started_at), Some(completed_at)) if method == "item/completed" => {
            let started_at = timing(started_at)?;
            if timing(completed_at)? < started_at {
                return Err(ProviderError::Rejected);
            }
            Ok(Some(started_at))
        }
        _ => Err(ProviderError::Rejected),
    }
}

// Snapshots can replay older turns. Carry only identifiers and closed lifecycle
// metadata, including for nested items. Live assistant output has its own path.
fn project_thread_snapshot(payload: &Value) -> Value {
    let thread = &payload["thread"];
    let mut projected = json!({"thread": {"id": thread["id"]}});
    if let Some(turns) = thread.get("turns").and_then(Value::as_array) {
        projected["thread"]["turns"] = Value::Array(
            turns
                .iter()
                .filter(|turn| direct_reference(turn, "id").is_ok())
                .map(project_turn_snapshot)
                .collect(),
        );
    }
    projected
}

fn project_turn_snapshot(turn: &Value) -> Value {
    let mut projected = json!({"id": turn["id"]});
    if let Some(status @ ("inProgress" | "completed" | "interrupted" | "failed")) =
        turn.get("status").and_then(Value::as_str)
    {
        projected["status"] = json!(status);
    }
    for key in ["startedAtMs", "completedAtMs", "durationMs"] {
        if let Some(value) = turn.get(key).and_then(Value::as_i64) {
            projected[key] = json!(value);
        }
    }
    if let Some(items) = turn.get("items").and_then(Value::as_array) {
        projected["items"] = Value::Array(items.iter().filter_map(project_snapshot_item).collect());
    }
    projected
}

fn project_snapshot_item(item: &Value) -> Option<Value> {
    let id = direct_reference(item, "id").ok()?;
    let kind = item.get("type")?.as_str()?;
    matches!(
        kind,
        "userMessage" | "agentMessage" | "reasoning" | "dynamicToolCall" | "webSearch" | "sleep"
    )
    .then(|| json!({"id": id, "type": kind}))
}

fn project_message_lifecycle(method: &str, params: &Value) -> Value {
    let timestamp = if method == "item/started" {
        "startedAtMs"
    } else {
        "completedAtMs"
    };
    let item = &params["item"];
    let mut projected_item = json!({"id": item["id"], "type": item["type"]});
    if item["type"] == "agentMessage" {
        if let Some(text) = item
            .get("text")
            .and_then(Value::as_str)
            .filter(|text| text.len() <= MAXIMUM_TEXT_BYTES)
        {
            projected_item["text"] = json!(text);
        }
        if let Some(phase @ ("commentary" | "final_answer")) =
            item.get("phase").and_then(Value::as_str)
        {
            projected_item["phase"] = json!(phase);
        }
    }
    json!({
        "threadId": params["threadId"],
        "turnId": params["turnId"],
        (timestamp): params[timestamp],
        "item": projected_item,
    })
}

fn validate_allowed_notification(method: &str, params: &Value) -> Result<(), ProviderError> {
    let object = params.as_object().ok_or(ProviderError::Rejected)?;
    if matches!(method, "item/started" | "item/completed") {
        let timestamp_key = if method == "item/started" {
            "startedAtMs"
        } else {
            "completedAtMs"
        };
        if object
            .get(timestamp_key)
            .and_then(Value::as_i64)
            .is_none_or(|timestamp| timestamp <= 0)
        {
            return Err(ProviderError::Rejected);
        }
        let item_type = object
            .get("item")
            .and_then(Value::as_object)
            .and_then(|item| item.get("type"))
            .and_then(Value::as_str)
            .ok_or(ProviderError::Rejected)?;
        if !matches!(item_type, "userMessage" | "agentMessage") {
            return Err(ProviderError::Rejected);
        }
    }
    if method == "item/agentMessage/delta"
        && object
            .get("delta")
            .and_then(Value::as_str)
            .is_none_or(|delta| delta.len() > MAXIMUM_TEXT_BYTES)
    {
        return Err(ProviderError::Rejected);
    }
    Ok(())
}

struct ProjectedCodexDynamicTools {
    protocol_values: Vec<Value>,
    definitions: BTreeMap<String, ModelToolOffer>,
    fingerprints: BTreeMap<String, String>,
}

fn project_codex_dynamic_tools(
    tools: &[ModelToolDefinition],
) -> Result<ProjectedCodexDynamicTools, ProviderError> {
    let mut protocol_values = Vec::with_capacity(tools.len());
    let mut definitions = BTreeMap::new();
    let mut fingerprints = BTreeMap::new();
    for tool in tools {
        tool.validate()?;
        if !tool.strict
            || definitions
                .insert(
                    tool.provider_name.clone(),
                    ModelToolOffer::new(tool.clone()),
                )
                .is_some()
        {
            return Err(ProviderError::Rejected);
        }
        // The wire projection can omit constraints. Keep local admission
        // bound to the complete definition accepted for this tool.
        let projected_schema = project_codex_argument_schema(&tool.parameters)?;
        let fingerprint = codex_schema_projection_fingerprint(tool, &projected_schema)?;
        fingerprints.insert(tool.provider_name.clone(), fingerprint);
        protocol_values.push(json!({
            "type": "function",
            "name": tool.provider_name,
            "description": tool.description,
            "inputSchema": projected_schema,
            "deferLoading": false,
        }));
    }
    Ok(ProjectedCodexDynamicTools {
        protocol_values,
        definitions,
        fingerprints,
    })
}

fn projected_closed_object_required(
    object: &serde_json::Map<String, Value>,
    properties: &serde_json::Map<String, Value>,
) -> Result<Vec<Value>, ProviderError> {
    let required = match object.get("required") {
        None => Vec::new(),
        Some(Value::Array(values)) => values.clone(),
        Some(_) => return Err(ProviderError::Rejected),
    };
    let mut required_names = BTreeSet::new();
    for value in &required {
        let name = value.as_str().ok_or(ProviderError::Rejected)?;
        if !properties.contains_key(name) || !required_names.insert(name.to_owned()) {
            return Err(ProviderError::Rejected);
        }
    }
    Ok(required)
}

fn project_codex_argument_schema(schema: &Value) -> Result<Value, ProviderError> {
    let object = schema.as_object().ok_or(ProviderError::Rejected)?;
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "$schema" | "type" | "properties" | "required" | "additionalProperties"
        )
    }) || object
        .get("$schema")
        .is_some_and(|value| value.as_str() != Some("https://json-schema.org/draft/2020-12/schema"))
        || object.get("type").and_then(Value::as_str) != Some("object")
        || object.get("additionalProperties").and_then(Value::as_bool) != Some(false)
    {
        return Err(ProviderError::Rejected);
    }
    let properties = object
        .get("properties")
        .and_then(Value::as_object)
        .ok_or(ProviderError::Rejected)?;
    if properties.len() > 128 {
        return Err(ProviderError::Rejected);
    }
    let mut projected_properties = serde_json::Map::new();
    for (name, property) in properties {
        if !valid_identifier(name) {
            return Err(ProviderError::Rejected);
        }
        projected_properties.insert(name.clone(), project_codex_schema_node(property, 0)?);
    }
    let required = projected_closed_object_required(object, properties)?;
    Ok(json!({
        "type": "object",
        "properties": projected_properties,
        "required": required,
        "additionalProperties": false,
    }))
}

fn project_codex_schema_node(schema: &Value, depth: usize) -> Result<Value, ProviderError> {
    if depth > 16 {
        return Err(ProviderError::Rejected);
    }
    let object = schema.as_object().ok_or(ProviderError::Rejected)?;
    if let Some(one_of) = object.get("oneOf") {
        if object
            .keys()
            .any(|key| !matches!(key.as_str(), "oneOf" | "description"))
        {
            return Err(ProviderError::Rejected);
        }
        let alternatives = one_of.as_array().ok_or(ProviderError::Rejected)?;
        if alternatives.is_empty() || alternatives.len() > 512 {
            return Err(ProviderError::Rejected);
        }
        let mut values = Vec::with_capacity(alternatives.len());
        let mut unique = BTreeSet::new();
        for alternative in alternatives {
            let alternative = alternative.as_object().ok_or(ProviderError::Rejected)?;
            if alternative
                .keys()
                .any(|key| !matches!(key.as_str(), "const" | "description"))
            {
                return Err(ProviderError::Rejected);
            }
            if let Some(description) = alternative.get("description") {
                validate_codex_schema_description(
                    description.as_str().ok_or(ProviderError::Rejected)?,
                )?;
            }
            let value = alternative
                .get("const")
                .and_then(Value::as_str)
                .ok_or(ProviderError::Rejected)?;
            if value.is_empty() || value.len() > 512 || !unique.insert(value) {
                return Err(ProviderError::Rejected);
            }
            values.push(Value::String(value.to_owned()));
        }
        let description = object
            .get("description")
            .map(|value| value.as_str().ok_or(ProviderError::Rejected))
            .transpose()?
            .unwrap_or_default();
        validate_codex_schema_description(description)?;
        let mut projected = serde_json::Map::from_iter([
            ("type".to_owned(), Value::String("string".to_owned())),
            ("enum".to_owned(), Value::Array(values)),
        ]);
        if !description.is_empty() {
            projected.insert(
                "description".to_owned(),
                Value::String(description.to_owned()),
            );
        }
        return Ok(Value::Object(projected));
    }
    if let Some(any_of) = object.get("anyOf") {
        if object
            .keys()
            .any(|key| !matches!(key.as_str(), "anyOf" | "description"))
        {
            return Err(ProviderError::Rejected);
        }
        let alternatives = any_of.as_array().ok_or(ProviderError::Rejected)?;
        let [value, null] = alternatives.as_slice() else {
            return Err(ProviderError::Rejected);
        };
        let (value, null) = if null.get("type").and_then(Value::as_str) == Some("null") {
            (value, null)
        } else if value.get("type").and_then(Value::as_str) == Some("null") {
            (null, value)
        } else {
            return Err(ProviderError::Rejected);
        };
        if null.as_object().is_none_or(|object| object.len() != 1) {
            return Err(ProviderError::Rejected);
        }
        let mut projected = project_codex_schema_node(value, depth + 1)?;
        if let Some(description) = object.get("description") {
            let description = description.as_str().ok_or(ProviderError::Rejected)?;
            validate_codex_schema_description(description)?;
            projected
                .as_object_mut()
                .ok_or(ProviderError::Rejected)?
                .insert(
                    "description".to_owned(),
                    Value::String(description.to_owned()),
                );
        }
        return Ok(projected);
    }
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "type"
                | "description"
                | "enum"
                | "minLength"
                | "maxLength"
                | "minimum"
                | "maximum"
                | "properties"
                | "required"
                | "additionalProperties"
                | "items"
                | "minItems"
                | "maxItems"
                | "uniqueItems"
        )
    }) {
        return Err(ProviderError::Rejected);
    }
    if let Some(schema_types) = object.get("type").and_then(Value::as_array) {
        return project_codex_nullable_scalar_union(object, schema_types);
    }
    let schema_type = object
        .get("type")
        .and_then(Value::as_str)
        .ok_or(ProviderError::Rejected)?;
    if !matches!(
        schema_type,
        "string" | "integer" | "number" | "boolean" | "object" | "array"
    ) {
        return Err(ProviderError::Rejected);
    }
    let description = object
        .get("description")
        .map(|value| value.as_str().ok_or(ProviderError::Rejected))
        .transpose()?
        .unwrap_or_default();
    validate_codex_schema_description(description)?;
    let mut constraint_notes = Vec::new();
    match schema_type {
        "string" => {
            let minimum = optional_u64(object, "minLength")?;
            let maximum = optional_u64(object, "maxLength")?;
            if minimum
                .zip(maximum)
                .is_some_and(|(minimum, maximum)| minimum > maximum)
            {
                return Err(ProviderError::Rejected);
            }
            if let Some(minimum) = minimum {
                constraint_notes.push(format!("minimum length {minimum}"));
            }
            if let Some(maximum) = maximum {
                constraint_notes.push(format!("maximum length {maximum}"));
            }
        }
        "integer" | "number" => {
            let minimum = optional_number(object, "minimum")?;
            let maximum = optional_number(object, "maximum")?;
            if minimum
                .zip(maximum)
                .is_some_and(|(minimum, maximum)| minimum > maximum)
            {
                return Err(ProviderError::Rejected);
            }
            if let Some(minimum) = minimum {
                constraint_notes.push(format!("minimum {minimum}"));
            }
            if let Some(maximum) = maximum {
                constraint_notes.push(format!("maximum {maximum}"));
            }
        }
        "boolean" => {
            if object.contains_key("minLength")
                || object.contains_key("maxLength")
                || object.contains_key("minimum")
                || object.contains_key("maximum")
            {
                return Err(ProviderError::Rejected);
            }
        }
        "object" => {
            if object.contains_key("enum")
                || object.contains_key("minLength")
                || object.contains_key("maxLength")
                || object.contains_key("minimum")
                || object.contains_key("maximum")
                || object.contains_key("items")
                || object.contains_key("minItems")
                || object.contains_key("maxItems")
                || object.contains_key("uniqueItems")
                || object.get("additionalProperties").and_then(Value::as_bool) != Some(false)
            {
                return Err(ProviderError::Rejected);
            }
            let properties = object
                .get("properties")
                .and_then(Value::as_object)
                .ok_or(ProviderError::Rejected)?;
            if properties.len() > 128 {
                return Err(ProviderError::Rejected);
            }
            let mut projected_properties = serde_json::Map::new();
            for (name, property) in properties {
                if !valid_identifier(name) {
                    return Err(ProviderError::Rejected);
                }
                projected_properties.insert(
                    name.clone(),
                    project_codex_schema_node(property, depth + 1)?,
                );
            }
            let required = projected_closed_object_required(object, properties)?;
            let mut projected = serde_json::Map::from_iter([
                ("type".to_owned(), Value::String("object".to_owned())),
                ("properties".to_owned(), Value::Object(projected_properties)),
                ("required".to_owned(), Value::Array(required)),
                ("additionalProperties".to_owned(), Value::Bool(false)),
            ]);
            if !description.is_empty() {
                projected.insert(
                    "description".to_owned(),
                    Value::String(description.to_owned()),
                );
            }
            return Ok(Value::Object(projected));
        }
        "array" => {
            if object.contains_key("enum")
                || object.contains_key("minLength")
                || object.contains_key("maxLength")
                || object.contains_key("minimum")
                || object.contains_key("maximum")
                || object.contains_key("properties")
                || object.contains_key("required")
                || object.contains_key("additionalProperties")
            {
                return Err(ProviderError::Rejected);
            }
            let items = object.get("items").ok_or(ProviderError::Rejected)?;
            let minimum = optional_u64(object, "minItems")?;
            let maximum = optional_u64(object, "maxItems")?;
            if minimum
                .zip(maximum)
                .is_some_and(|(minimum, maximum)| minimum > maximum)
            {
                return Err(ProviderError::Rejected);
            }
            if object
                .get("uniqueItems")
                .is_some_and(|value| value.as_bool().is_none())
            {
                return Err(ProviderError::Rejected);
            }
            if let Some(minimum) = minimum {
                constraint_notes.push(format!("minimum items {minimum}"));
            }
            if let Some(maximum) = maximum {
                constraint_notes.push(format!("maximum items {maximum}"));
            }
            let mut projected = serde_json::Map::from_iter([
                ("type".to_owned(), Value::String("array".to_owned())),
                (
                    "items".to_owned(),
                    project_codex_schema_node(items, depth + 1)?,
                ),
            ]);
            if object.get("uniqueItems").and_then(Value::as_bool) == Some(true) {
                projected.insert("uniqueItems".to_owned(), Value::Bool(true));
            }
            let projected_description =
                projected_codex_description(description, &constraint_notes)?;
            if !projected_description.is_empty() {
                projected.insert(
                    "description".to_owned(),
                    Value::String(projected_description),
                );
            }
            return Ok(Value::Object(projected));
        }
        _ => unreachable!("schema type was closed above"),
    }
    let mut projected = serde_json::Map::new();
    projected.insert("type".to_owned(), Value::String(schema_type.to_owned()));
    if let Some(values) = object.get("enum") {
        let values = values.as_array().ok_or(ProviderError::Rejected)?;
        if schema_type != "string"
            || values.is_empty()
            || values.len() > 100
            || values.iter().any(|value| {
                value
                    .as_str()
                    .is_none_or(|value| value.is_empty() || value.len() > 200)
            })
        {
            return Err(ProviderError::Rejected);
        }
        projected.insert("enum".to_owned(), Value::Array(values.clone()));
    }
    let projected_description = projected_codex_description(description, &constraint_notes)?;
    if !projected_description.is_empty() {
        projected.insert(
            "description".to_owned(),
            Value::String(projected_description),
        );
    }
    Ok(Value::Object(projected))
}

fn project_codex_nullable_scalar_union(
    object: &serde_json::Map<String, Value>,
    schema_types: &[Value],
) -> Result<Value, ProviderError> {
    if !(2..=5).contains(&schema_types.len())
        || object.keys().any(|key| {
            matches!(
                key.as_str(),
                "properties"
                    | "required"
                    | "additionalProperties"
                    | "items"
                    | "minItems"
                    | "maxItems"
                    | "uniqueItems"
            )
        })
    {
        return Err(ProviderError::Rejected);
    }
    let mut unique_types = BTreeSet::new();
    for schema_type in schema_types {
        let schema_type = schema_type.as_str().ok_or(ProviderError::Rejected)?;
        if !matches!(
            schema_type,
            "string" | "integer" | "number" | "boolean" | "null"
        ) || !unique_types.insert(schema_type)
        {
            return Err(ProviderError::Rejected);
        }
    }
    if !unique_types.contains("null") || unique_types.len() < 2 {
        return Err(ProviderError::Rejected);
    }

    let description = object
        .get("description")
        .map(|value| value.as_str().ok_or(ProviderError::Rejected))
        .transpose()?
        .unwrap_or_default();
    validate_codex_schema_description(description)?;

    let mut constraint_notes = Vec::new();
    let minimum_length = optional_u64(object, "minLength")?;
    let maximum_length = optional_u64(object, "maxLength")?;
    if (minimum_length.is_some() || maximum_length.is_some()) && !unique_types.contains("string") {
        return Err(ProviderError::Rejected);
    }
    if minimum_length
        .zip(maximum_length)
        .is_some_and(|(minimum, maximum)| minimum > maximum)
    {
        return Err(ProviderError::Rejected);
    }
    if let Some(minimum) = minimum_length {
        constraint_notes.push(format!("minimum length {minimum}"));
    }
    if let Some(maximum) = maximum_length {
        constraint_notes.push(format!("maximum length {maximum}"));
    }

    let minimum = optional_number(object, "minimum")?;
    let maximum = optional_number(object, "maximum")?;
    if (minimum.is_some() || maximum.is_some())
        && !unique_types.contains("integer")
        && !unique_types.contains("number")
    {
        return Err(ProviderError::Rejected);
    }
    if minimum
        .zip(maximum)
        .is_some_and(|(minimum, maximum)| minimum > maximum)
    {
        return Err(ProviderError::Rejected);
    }
    if let Some(minimum) = minimum {
        constraint_notes.push(format!("minimum {minimum}"));
    }
    if let Some(maximum) = maximum {
        constraint_notes.push(format!("maximum {maximum}"));
    }

    let mut projected =
        serde_json::Map::from_iter([("type".to_owned(), Value::Array(schema_types.to_vec()))]);
    if let Some(values) = object.get("enum") {
        let values = values.as_array().ok_or(ProviderError::Rejected)?;
        if values.is_empty()
            || values.len() > 100
            || values.iter().any(|value| {
                !codex_scalar_union_accepts(value, &unique_types)
                    || value
                        .as_str()
                        .is_some_and(|value| value.is_empty() || value.len() > 200)
            })
        {
            return Err(ProviderError::Rejected);
        }
        projected.insert("enum".to_owned(), Value::Array(values.clone()));
    }
    let projected_description = projected_codex_description(description, &constraint_notes)?;
    if !projected_description.is_empty() {
        projected.insert(
            "description".to_owned(),
            Value::String(projected_description),
        );
    }
    Ok(Value::Object(projected))
}

fn codex_scalar_union_accepts(value: &Value, schema_types: &BTreeSet<&str>) -> bool {
    match value {
        Value::Null => schema_types.contains("null"),
        Value::Bool(_) => schema_types.contains("boolean"),
        Value::String(_) => schema_types.contains("string"),
        Value::Number(number) => {
            schema_types.contains("number")
                || (schema_types.contains("integer")
                    && (number.as_i64().is_some() || number.as_u64().is_some()))
        }
        Value::Array(_) | Value::Object(_) => false,
    }
}

fn validate_codex_schema_description(description: &str) -> Result<(), ProviderError> {
    if description.len() > 2_000
        || description
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err(ProviderError::Rejected);
    }
    Ok(())
}

fn projected_codex_description(
    description: &str,
    constraint_notes: &[String],
) -> Result<String, ProviderError> {
    let mut projected = description.to_owned();
    if !constraint_notes.is_empty() {
        if !projected.is_empty() {
            projected.push(' ');
        }
        projected.push_str("Accepted value constraints: ");
        projected.push_str(&constraint_notes.join(", "));
        projected.push('.');
    }
    if projected.len() > 4_096 {
        return Err(ProviderError::Rejected);
    }
    Ok(projected)
}

fn optional_u64(
    object: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<u64>, ProviderError> {
    object
        .get(key)
        .map(|value| value.as_u64().ok_or(ProviderError::Rejected))
        .transpose()
}

fn optional_number(
    object: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<f64>, ProviderError> {
    object
        .get(key)
        .map(|value| {
            value
                .as_f64()
                .filter(|value| value.is_finite())
                .ok_or(ProviderError::Rejected)
        })
        .transpose()
}

fn codex_schema_projection_fingerprint(
    tool: &ModelToolDefinition,
    projected_schema: &Value,
) -> Result<String, ProviderError> {
    let canonical = canonical_json_value(json!({
        "format": "graphql-orm-ai/codex-dynamic-tool-schema-projection/v1",
        "descriptorFingerprint": tool.fingerprint,
        "canonicalSchema": tool.parameters,
        "projectedSchema": projected_schema,
    }));
    let encoded = serde_json::to_vec(&canonical).map_err(|_| ProviderError::Rejected)?;
    Ok(hex::encode(Sha256::digest(encoded)))
}

fn canonical_json_value(value: Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .into_iter()
                .map(|(key, value)| (key, canonical_json_value(value)))
                .collect::<BTreeMap<_, _>>()
                .into_iter()
                .collect(),
        ),
        Value::Array(values) => {
            Value::Array(values.into_iter().map(canonical_json_value).collect())
        }
        value => value,
    }
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAXIMUM_IDENTIFIER_BYTES
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b':' | b'/')
        })
}

fn valid_version(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAXIMUM_VERSION_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b'"' && byte != b'\\')
}

fn valid_reference(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= 1_024
        && !value.bytes().any(|byte| byte.is_ascii_control())
}

fn registration_identity(registration: &AiCodexAppServerRegistration) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"graphql-orm-ai/codex-app-server-registration/v4\0");
    for value in [
        registration.provider_profile_id.as_str(),
        registration.logical_model.as_str(),
        registration.executable_sha256.as_str(),
        registration.executable_version.as_str(),
        registration.sandbox_profile.as_str(),
        registration.protocol_version.as_str(),
    ] {
        hasher.update((value.len() as u64).to_be_bytes());
        hasher.update(value.as_bytes());
    }
    let profile = registration.launch_profile.identity_label();
    hasher.update((profile.len() as u64).to_be_bytes());
    hasher.update(profile.as_bytes());
    hasher.update((registration.bootstrap_instructions.fingerprint().len() as u64).to_be_bytes());
    hasher.update(registration.bootstrap_instructions.fingerprint().as_bytes());
    if let Some(profile) = &registration.reasoning_effort_profile {
        hasher.update(b"profile\0");
        hasher.update((profile.model().len() as u64).to_be_bytes());
        hasher.update(profile.model().as_bytes());
        hasher.update(profile.default().as_str().as_bytes());
        for effort in profile.supported() {
            hasher.update(effort.as_str().as_bytes());
            hasher.update(b"\0");
        }
    } else {
        hasher.update(b"no-profile\0");
    }
    // Keep legacy false registration bytes unchanged. This marker is immutable transport
    // policy, not a request/source claim, and changes every derived capability fingerprint.
    if registration.guarded_tool_result_source_delivery {
        hasher.update(b"guarded-tool-result-source-delivery-v1\0");
    }
    if let Some(versions) = &registration.supported_versions {
        hasher.update(b"supported-versions-v1\0");
        for version in versions.versions() {
            hasher.update((version.len() as u64).to_be_bytes());
            hasher.update(version.as_bytes());
        }
    }
    hex::encode(hasher.finalize())
}

#[cfg(all(test, feature = "tool-media-image"))]
#[path = "codex_tool_media.rs"]
mod tool_media_tests;

#[cfg(test)]
pub(crate) mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::path::PathBuf;
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{self, Receiver};
    use std::thread::{self, JoinHandle};

    use agql_auth::{
        AccessTokenMetadata, AuthPrincipal, AuthUser, FixedClock, PrincipalReference,
        SessionContext,
    };
    use futures::stream;
    use graphql_orm::graphql::orm::{
        AiMutationExecutionPolicy, GraphqlEntitySemanticMetadata, GraphqlOperationCatalog,
        GraphqlOperationKind, GraphqlSemanticArgumentDescriptor, GraphqlSemanticCatalog,
        GraphqlSemanticClassification, GraphqlSemanticCollectionBound, GraphqlSemanticExport,
        GraphqlSemanticFieldMetadata, GraphqlSemanticOperationDescriptor,
        GraphqlSemanticRelationshipCardinality, GraphqlSemanticRelationshipDescriptor,
        GraphqlSemanticResultDisclosure, GraphqlSemanticTypeKind, GraphqlSemanticTypeRef,
        GraphqlSubscriptionConditionField, GraphqlSubscriptionConditionOperator,
        GraphqlSubscriptionObservationDescriptor, GraphqlSubscriptionReplayMode,
    };
    use graphql_orm::prelude::*;

    use super::*;
    use crate::{
        AiGraphqlMutationCapabilityCatalog, AiGraphqlQueryCapabilityCatalog,
        AiGraphqlQueryCapabilityLimits, AiGraphqlSubscriptionCapabilityCatalog,
        AiGraphqlSubscriptionCapabilityLimits, AiProviderSessionDeletionService, AiRunId, AiScope,
        AiSessionId, AiToolCatalog, AiToolId, GraphqlExecutionTargetId, ProviderDynamicToolResult,
        ProviderEvent,
    };
    use uuid::Uuid;

    #[tokio::test]
    async fn declared_versions_refuse_legacy_launch_before_thread_creation() {
        let counters = Arc::new(Counters::new());
        let pool = pool(counters.clone(), 1, 2);
        let registration =
            Arc::new((*registration("1.0.0")).clone().with_supported_versions(
                AiCodexAppServerSupportedVersions::exact(["1.0.0"]).unwrap(),
            ));
        assert_eq!(
            pool.check_version_readiness(&registration).await,
            AiCodexAppServerVersionReadiness::Missing
        );
        assert!(pool.entry(binding(), registration).await.is_err());
        assert_eq!(counters.created_threads.load(Ordering::SeqCst), 0);
        assert_eq!(counters.kills.load(Ordering::SeqCst), 1);
        assert_eq!(pool.inner.admission.available_permits(), 1);
    }

    struct VersionFactory {
        counters: Arc<Counters>,
        startup: AiCodexAppServerVersionObservation,
        launch: AiCodexAppServerVersionObservation,
        stall: bool,
    }
    #[async_trait]
    impl AiCodexAppServerRunProcessFactory for VersionFactory {
        async fn observe_version(
            &self,
            _: &AiCodexAppServerRegistration,
        ) -> AiCodexAppServerVersionObservation {
            if self.stall {
                std::future::pending::<()>().await;
            }
            self.startup.clone()
        }
        async fn launch(
            &self,
            registration: Arc<AiCodexAppServerRegistration>,
        ) -> Result<AiCodexAppServerLaunchedProcess, ProviderError> {
            Ok(FakeFactory {
                counters: self.counters.clone(),
            }
            .launch(registration)
            .await?
            .with_version_observation(self.launch.clone()))
        }
    }

    fn version_pool(
        counters: Arc<Counters>,
        startup: AiCodexAppServerVersionObservation,
        launch: AiCodexAppServerVersionObservation,
        stall: bool,
    ) -> AiCodexAppServerRunPool {
        let limits = AiCodexAppServerRunLimits::new(
            1,
            2,
            Duration::from_millis(20),
            Duration::from_secs(1),
            Duration::from_secs(1),
            Duration::from_secs(1),
        )
        .unwrap();
        AiCodexAppServerRunPool::new(
            Arc::new(VersionFactory {
                counters,
                startup,
                launch,
                stall,
            }),
            limits,
        )
    }
    fn declared_registration() -> Arc<AiCodexAppServerRegistration> {
        Arc::new((*registration("1.0.0")).clone().with_supported_versions(
            AiCodexAppServerSupportedVersions::exact(["1.0.0", "1.0.1"]).unwrap(),
        ))
    }
    fn version_observation(version: &str, digest: char) -> AiCodexAppServerVersionObservation {
        AiCodexAppServerVersionObservation::from_version_output(
            format!("codex-cli {version}\n").as_bytes(),
            true,
            &digest.to_string().repeat(64),
        )
    }
    #[tokio::test]
    async fn version_readiness_rechecks_launch_and_preserves_cleanup() {
        use AiCodexAppServerVersionReadiness as R;
        let registration = declared_registration();
        for (observation, expected) in [
            (version_observation("1.0.0", 'a'), R::Supported),
            (version_observation("1.0.1", 'a'), R::IdentityMismatch),
            (version_observation("1.0.0", 'b'), R::IdentityMismatch),
            (version_observation("1.0.2", 'a'), R::Unsupported),
            (AiCodexAppServerVersionObservation::missing(), R::Missing),
            (
                AiCodexAppServerVersionObservation::probe_failed(),
                R::ProbeFailed,
            ),
            (version_observation("garbage", 'a'), R::Unparseable),
        ] {
            let counters = Arc::new(Counters::new());
            let pool = version_pool(
                counters.clone(),
                version_observation("1.0.0", 'a'),
                observation.clone(),
                false,
            );
            assert_eq!(
                pool.check_version_readiness(&registration).await,
                R::Supported
            );
            let result = pool.entry(binding(), registration.clone()).await;
            if expected == R::Supported {
                assert!(result.is_ok());
                drop(result);
                pool.inner.entries.lock().await.clear();
            } else {
                let Err(error) = result else {
                    panic!("launch admitted incompatible image")
                };
                assert!(
                    matches!(codex_dispatch_outcome(Err(error)), AiProviderDispatchOutcome::RejectedBeforeDispatch(ProviderError::CodexVersionRefused(r)) if r == expected)
                );
            }
            assert_eq!(counters.kills.load(Ordering::SeqCst), 1);
            assert_eq!(counters.created_threads.load(Ordering::SeqCst), 0);
            assert_eq!(counters.turns.load(Ordering::SeqCst), 0);
            assert_eq!(pool.inner.admission.available_permits(), 1);
            // Check startup independently: no process launch or turn is needed.
            let pool = version_pool(counters.clone(), observation.clone(), observation, false);
            assert_eq!(pool.check_version_readiness(&registration).await, expected);
            let launches = counters.launches.load(Ordering::SeqCst);
            let cursor = crate::AiProviderSessionCursor::new(
                "codex.app_server.thread.v2",
                "thread-retained-test",
            )
            .unwrap();
            pool.delete_or_confirm_detached_thread_absent(registration.clone(), &cursor)
                .await
                .unwrap();
            assert_eq!(counters.launches.load(Ordering::SeqCst), launches + 2);
            assert_eq!(counters.deleted_threads.load(Ordering::SeqCst), 1);
            assert_eq!(counters.absence_confirmations.load(Ordering::SeqCst), 1);
            assert_eq!(counters.turns.load(Ordering::SeqCst), 0);
            assert_eq!(pool.check_version_readiness(&registration).await, expected);
            counters.absence_confirmed.store(false, Ordering::SeqCst);
            assert!(
                pool.delete_or_confirm_detached_thread_absent(registration.clone(), &cursor)
                    .await
                    .is_err()
            );
        }
    }
    #[tokio::test]
    async fn unsupported_registered_image_can_still_delete_old_retained_resources() {
        let counters = Arc::new(Counters::new());
        let registration =
            Arc::new((*registration("1.0.0")).clone().with_supported_versions(
                AiCodexAppServerSupportedVersions::exact(["1.0.1"]).unwrap(),
            ));
        let pool = version_pool(
            counters.clone(),
            version_observation("1.0.0", 'a'),
            version_observation("1.0.0", 'a'),
            false,
        );
        assert_eq!(
            pool.check_version_readiness(&registration).await,
            AiCodexAppServerVersionReadiness::Unsupported
        );
        assert!(matches!(
            pool.entry(binding(), registration.clone()).await,
            Err(ProviderError::CodexVersionRefused(
                AiCodexAppServerVersionReadiness::Unsupported
            ))
        ));
        let cursor = crate::AiProviderSessionCursor::new(
            "codex.app_server.thread.v2",
            "thread-retained-test",
        )
        .unwrap();
        pool.delete_or_confirm_detached_thread_absent(registration.clone(), &cursor)
            .await
            .unwrap();
        assert_eq!(counters.deleted_threads.load(Ordering::SeqCst), 1);
        assert_eq!(counters.absence_confirmations.load(Ordering::SeqCst), 1);
        assert_eq!(counters.turns.load(Ordering::SeqCst), 0);
        assert_eq!(counters.created_threads.load(Ordering::SeqCst), 0);
        assert_eq!(
            pool.check_version_readiness(&registration).await,
            AiCodexAppServerVersionReadiness::Unsupported
        );
        assert_eq!(pool.inner.admission.available_permits(), 1);
    }

    #[tokio::test]
    async fn version_readiness_timeout_and_undeclared_skip() {
        use AiCodexAppServerVersionReadiness as R;
        let counters = Arc::new(Counters::new());
        let pool = version_pool(
            counters.clone(),
            AiCodexAppServerVersionObservation::missing(),
            AiCodexAppServerVersionObservation::missing(),
            true,
        );
        assert_eq!(
            pool.check_version_readiness(&registration("1.0.0")).await,
            R::NotDeclared
        );
        assert_eq!(
            pool.check_version_readiness(&declared_registration()).await,
            R::ProbeFailed
        );
        assert_eq!(counters.launches.load(Ordering::SeqCst), 0);
    }
    struct UnavailableVersionFactory {
        stall: bool,
    }
    #[async_trait]
    impl AiCodexAppServerRunProcessFactory for UnavailableVersionFactory {
        async fn launch(
            &self,
            _: Arc<AiCodexAppServerRegistration>,
        ) -> Result<AiCodexAppServerLaunchedProcess, ProviderError> {
            if self.stall {
                std::future::pending::<()>().await;
            }
            Err(ProviderError::Unavailable)
        }
    }
    #[tokio::test]
    async fn declared_version_launch_failure_and_timeout_are_pre_transport() {
        for stall in [false, true] {
            let limits = AiCodexAppServerRunLimits::new(
                1,
                2,
                Duration::from_millis(20),
                Duration::from_secs(1),
                Duration::from_secs(1),
                Duration::from_secs(1),
            )
            .unwrap();
            let pool =
                AiCodexAppServerRunPool::new(Arc::new(UnavailableVersionFactory { stall }), limits);
            let Err(error) = pool.entry(binding(), declared_registration()).await else {
                panic!("missing launch admitted")
            };
            assert!(matches!(
                codex_dispatch_outcome(Err(error)),
                AiProviderDispatchOutcome::RejectedBeforeDispatch(
                    ProviderError::CodexVersionRefused(
                        AiCodexAppServerVersionReadiness::ProbeFailed
                    )
                )
            ));
            assert_eq!(pool.inner.admission.available_permits(), 1);
            assert!(matches!(
                pool.entry(binding(), registration("1.0.0")).await,
                Err(ProviderError::Unavailable)
            ));
        }
    }

    #[test]
    fn supported_versions_are_identity_bound_and_order_independent() {
        let original = registration("1.0.0");
        let a = (*original).clone().with_supported_versions(
            AiCodexAppServerSupportedVersions::exact(["1.0.0", "1.0.1"]).unwrap(),
        );
        let b = (*original).clone().with_supported_versions(
            AiCodexAppServerSupportedVersions::exact(["1.0.1", "1.0.0"]).unwrap(),
        );
        assert_eq!(a.identity(), b.identity());
        assert_ne!(a.identity(), original.identity());
        let base = dynamic_registration("1.0.0");
        let binding = capability_session_binding(&base, ModelReasoningEffort::Unspecified);
        let admitted = (*base)
            .clone()
            .with_capability_session_binding(binding.clone())
            .unwrap();
        let declared = admitted
            .with_supported_versions(AiCodexAppServerSupportedVersions::exact(["1.0.0"]).unwrap());
        assert!(!declared.admits_provider_session_fingerprint(binding.fingerprint()));
        assert!(declared.with_capability_session_binding(binding).is_err());
    }

    #[test]
    fn supported_version_does_not_relax_protocol_validation() {
        let registration = declared_registration();
        assert!(
            registration
                .version_readiness(&version_observation("1.0.0", 'a'))
                .is_ready()
        );
        let mut actor = initialized_protocol_actor();
        assert!(
            actor
                .accept(br#"{"method":"unknown/future/frame","params":{}}"#)
                .is_err()
        );
    }

    #[test]
    fn dispatch_classifier_proves_only_typed_pre_turn_rejections() {
        assert!(matches!(
            codex_dispatch_outcome(Err(ProviderError::RetainedTurnRejected(
                crate::AiCodexRetainedTurnRejection::ResumeLifecycle,
            ))),
            AiProviderDispatchOutcome::RejectedBeforeDispatch(ProviderError::RetainedTurnRejected(
                crate::AiCodexRetainedTurnRejection::ResumeLifecycle
            ))
        ));
        assert!(matches!(
            codex_dispatch_outcome(Err(ProviderError::NewlyBoundTurnRejected(
                crate::AiCodexBoundTurnRejection::ActivationUnavailable,
            ))),
            AiProviderDispatchOutcome::RejectedBeforeDispatch(
                ProviderError::NewlyBoundTurnRejected(
                    crate::AiCodexBoundTurnRejection::ActivationUnavailable
                )
            )
        ));
        assert!(matches!(
            codex_dispatch_outcome(Err(ProviderError::Rejected)),
            AiProviderDispatchOutcome::FailedAfterPossibleDispatch(ProviderError::Rejected)
        ));
    }

    mod canonical_tool_surface {
        use graphql_orm::prelude::*;

        #[derive(
            GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug,
        )]
        #[graphql_entity(
            table = "codex_profile_inventory",
            plural = "CodexProfileInventory",
            description = "Reviewed inventory records available to application workflows"
        )]
        pub struct CodexProfileInventoryRecord {
            #[primary_key]
            #[filterable(type = "string")]
            #[sortable]
            #[graphql_orm(description = "Stable public inventory identity")]
            pub id: String,
            #[graphql_orm(description = "Human-facing inventory label")]
            pub label: String,
            #[graphql_orm(description = "Internal field excluded from the AI projection")]
            pub internal_marker: String,
        }

        schema_roots! {
            entities: [CodexProfileInventoryRecord],
        }
    }

    struct AdmitCanonicalGeneratedTool;

    impl crate::AiGeneratedGraphqlOperationPolicy for AdmitCanonicalGeneratedTool {
        fn is_application_operation(&self, operation: &GraphqlResolverOperationDescriptor) -> bool {
            operation.entity_name() == "CodexProfileInventoryRecord"
        }
    }

    struct LiveCodexProcess {
        child: Child,
        stdin: ChildStdin,
        frames: Receiver<Vec<u8>>,
        reader: Option<JoinHandle<()>>,
    }

    impl LiveCodexProcess {
        fn launch(executable: &str, root: PathBuf) -> Self {
            Self::launch_with_profile(
                executable,
                root,
                AiCodexAppServerLaunchProfile::experimental_dynamic_tools_only_v1(
                    AiCodexAppServerModelToolMode::Direct,
                )
                .expect("direct-tool live profile should validate"),
            )
        }

        fn launch_with_profile(
            executable: &str,
            root: PathBuf,
            profile: AiCodexAppServerLaunchProfile,
        ) -> Self {
            assert!(root.is_absolute());
            assert!(root.is_dir());
            let mut command = Command::new(executable);
            command.args(profile.codex_arguments());
            let mut child = command
                .env_clear()
                .env("CODEX_HOME", &root)
                .env("HOME", &root)
                .env("PATH", "/usr/bin:/bin")
                .current_dir(&root)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .expect("reviewed Codex app-server should launch");
            let stdin = child.stdin.take().expect("stdin should be piped");
            let stdout = child.stdout.take().expect("stdout should be piped");
            let (sender, frames) = mpsc::channel();
            let reader = thread::spawn(move || {
                for line in BufReader::new(stdout).split(b'\n') {
                    let Ok(line) = line else {
                        break;
                    };
                    if sender.send(line).is_err() {
                        break;
                    }
                }
            });
            Self {
                child,
                stdin,
                frames,
                reader: Some(reader),
            }
        }

        fn send(&mut self, frame: &[u8]) {
            self.stdin
                .write_all(frame)
                .expect("protocol frame should write");
            self.stdin.flush().expect("protocol frame should flush");
        }

        fn receive(&self) -> Vec<u8> {
            self.frames
                .recv_timeout(Duration::from_secs(10))
                .expect("app-server should answer within the live-test bound")
        }
    }

    impl Drop for LiveCodexProcess {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            if let Some(reader) = self.reader.take() {
                let _ = reader.join();
            }
        }
    }

    struct Counters {
        launches: AtomicUsize,
        turns: AtomicUsize,
        interrupts: AtomicUsize,
        shutdowns: AtomicUsize,
        drops: AtomicUsize,
        kills: AtomicUsize,
        pending: AtomicBool,
        stream_error: AtomicBool,
        created_threads: AtomicUsize,
        created_dynamic_tools: AtomicUsize,
        bound_turns: AtomicUsize,
        retained_turns: AtomicUsize,
        deleted_threads: AtomicUsize,
        absence_confirmations: AtomicUsize,
        delete_fails: AtomicBool,
        absence_confirmed: AtomicBool,
        tool_free: AtomicBool,
        dynamic_arguments: StdMutex<Option<Value>>,
        reasoning_efforts: StdMutex<Vec<ModelReasoningEffort>>,
    }

    impl Counters {
        fn new() -> Self {
            Self {
                launches: AtomicUsize::new(0),
                turns: AtomicUsize::new(0),
                interrupts: AtomicUsize::new(0),
                shutdowns: AtomicUsize::new(0),
                drops: AtomicUsize::new(0),
                kills: AtomicUsize::new(0),
                pending: AtomicBool::new(false),
                stream_error: AtomicBool::new(false),
                created_threads: AtomicUsize::new(0),
                created_dynamic_tools: AtomicUsize::new(0),
                bound_turns: AtomicUsize::new(0),
                retained_turns: AtomicUsize::new(0),
                deleted_threads: AtomicUsize::new(0),
                absence_confirmations: AtomicUsize::new(0),
                delete_fails: AtomicBool::new(false),
                absence_confirmed: AtomicBool::new(true),
                tool_free: AtomicBool::new(false),
                dynamic_arguments: StdMutex::new(None),
                reasoning_efforts: StdMutex::new(Vec::new()),
            }
        }
    }

    struct FakeFactory {
        counters: Arc<Counters>,
    }

    #[async_trait]
    impl AiCodexAppServerRunProcessFactory for FakeFactory {
        fn supports_launch_profile(&self, _profile: AiCodexAppServerLaunchProfile) -> bool {
            true
        }

        async fn launch(
            &self,
            _registration: Arc<AiCodexAppServerRegistration>,
        ) -> Result<AiCodexAppServerLaunchedProcess, ProviderError> {
            self.counters.launches.fetch_add(1, Ordering::SeqCst);
            let process = Arc::new(FakeProcess {
                counters: self.counters.clone(),
            });
            let counters = self.counters.clone();
            Ok(AiCodexAppServerLaunchedProcess::new(
                process,
                Arc::new(move || {
                    counters.kills.fetch_add(1, Ordering::SeqCst);
                }),
            ))
        }
    }

    struct TextOnlyFactory;

    #[async_trait]
    impl AiCodexAppServerRunProcessFactory for TextOnlyFactory {
        async fn launch(
            &self,
            _registration: Arc<AiCodexAppServerRegistration>,
        ) -> Result<AiCodexAppServerLaunchedProcess, ProviderError> {
            Err(ProviderError::Unavailable)
        }
    }

    struct FakeProcess {
        counters: Arc<Counters>,
    }

    impl Drop for FakeProcess {
        fn drop(&mut self) {
            self.counters.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[async_trait]
    impl AiCodexAppServerRunProcess for FakeProcess {
        async fn create_empty_thread(
            &self,
            _model: &str,
            reasoning_effort: ModelReasoningEffort,
            _bootstrap: &AiCodexAppServerBootstrapInstructions,
            dynamic_tools: Vec<ModelToolDefinition>,
        ) -> Result<crate::AiProviderSessionCursor, ProviderError> {
            self.counters.created_threads.fetch_add(1, Ordering::SeqCst);
            self.counters
                .reasoning_efforts
                .lock()
                .expect("reasoning-effort fixture should not be poisoned")
                .push(reasoning_effort);
            self.counters
                .created_dynamic_tools
                .fetch_add(dynamic_tools.len(), Ordering::SeqCst);
            crate::AiProviderSessionCursor::new(
                "codex.app_server.thread.v2",
                "thread-retained-test",
            )
            .map_err(|_| ProviderError::Rejected)
        }

        async fn start_fresh_turn(
            &self,
            dispatch: AiCodexAppServerTurnDispatch,
        ) -> Result<ProviderEventStream, ProviderError> {
            let input = dispatch.turn_input();
            self.counters.turns.fetch_add(1, Ordering::SeqCst);
            self.counters
                .reasoning_efforts
                .lock()
                .expect("reasoning-effort fixture should not be poisoned")
                .push(input.reasoning_effort());
            if self.counters.pending.load(Ordering::SeqCst) {
                return Ok(Box::pin(stream::pending()));
            }
            if self.counters.stream_error.load(Ordering::SeqCst) {
                return Ok(Box::pin(stream::iter([Err(ProviderError::Rejected)])));
            }
            Ok(Box::pin(stream::iter([
                Ok(ProviderEvent::ResponseStarted { response_id: None }),
                Ok(ProviderEvent::TextDelta {
                    text: "ok".to_owned(),
                }),
                Ok(ProviderEvent::Usage {
                    input_tokens: 1,
                    output_tokens: 1,
                    cached_input_tokens: 0,
                }),
                Ok(ProviderEvent::ResponseCompleted { response_id: None }),
            ])))
        }

        async fn start_dynamic_turn(
            &self,
            dispatch: AiCodexAppServerTurnDispatch,
            responder: Arc<dyn ProviderDynamicToolResponder>,
        ) -> Result<ProviderEventStream, ProviderError> {
            let input = dispatch.turn_input();
            self.counters.turns.fetch_add(1, Ordering::SeqCst);
            self.counters
                .reasoning_efforts
                .lock()
                .expect("reasoning-effort fixture should not be poisoned")
                .push(input.reasoning_effort());
            if self.counters.pending.load(Ordering::SeqCst) {
                return Ok(Box::pin(stream::pending()));
            }
            if self.counters.tool_free.load(Ordering::SeqCst) {
                return Ok(Box::pin(stream::iter([
                    Ok(ProviderEvent::ResponseStarted { response_id: None }),
                    Ok(ProviderEvent::TextDelta {
                        text: "ok".to_owned(),
                    }),
                    Ok(ProviderEvent::Usage {
                        input_tokens: 1,
                        output_tokens: 1,
                        cached_input_tokens: 0,
                    }),
                    Ok(ProviderEvent::ResponseCompleted { response_id: None }),
                ])));
            }
            let definition = input
                .tools()
                .iter()
                .find(|tool| tool.provider_name == "inventory_count")
                .or_else(|| input.tools().first())
                .ok_or(ProviderError::Rejected)?;
            let arguments = self
                .counters
                .dynamic_arguments
                .lock()
                .expect("dynamic argument fixture should not be poisoned")
                .clone()
                .unwrap_or_else(|| json!({"Limit": 3}));
            let Ok(call) = ProviderDynamicToolCall::from_definition(
                "turn-dynamic-1",
                "call-dynamic-1",
                definition,
                arguments.clone(),
            ) else {
                return Ok(Box::pin(stream::iter([
                    Ok(ProviderEvent::ResponseStarted { response_id: None }),
                    Ok(ProviderEvent::TextDelta {
                        text: "ok".to_owned(),
                    }),
                    Ok(ProviderEvent::Usage {
                        input_tokens: 1,
                        output_tokens: 1,
                        cached_input_tokens: 0,
                    }),
                    Ok(ProviderEvent::ResponseCompleted { response_id: None }),
                ])));
            };
            let result = responder.respond(call).await?;
            if result.call_id() != "call-dynamic-1" || result.tool_id() != definition.tool_id {
                return Err(ProviderError::Rejected);
            }
            Ok(Box::pin(stream::iter([
                Ok(ProviderEvent::ResponseStarted {
                    response_id: Some("turn-dynamic-1".to_owned()),
                }),
                Ok(ProviderEvent::ToolCallStarted {
                    call_id: "call-dynamic-1".to_owned(),
                    tool_id: definition.tool_id.clone(),
                }),
                Ok(ProviderEvent::ToolArgumentsDelta {
                    call_id: "call-dynamic-1".to_owned(),
                    delta: arguments.to_string(),
                }),
                Ok(ProviderEvent::ToolCallCompleted {
                    call_id: "call-dynamic-1".to_owned(),
                    arguments,
                }),
                Ok(ProviderEvent::TextDelta {
                    text: "There are three.".to_owned(),
                }),
                Ok(ProviderEvent::Usage {
                    input_tokens: 10,
                    output_tokens: 4,
                    cached_input_tokens: 0,
                }),
                Ok(ProviderEvent::ResponseCompleted {
                    response_id: Some("turn-dynamic-1".to_owned()),
                }),
            ])))
        }

        async fn start_retained_turn(
            &self,
            _session: crate::AiOpenedProviderSession,
            dispatch: AiCodexAppServerTurnDispatch,
        ) -> Result<ProviderEventStream, ProviderError> {
            self.counters.retained_turns.fetch_add(1, Ordering::SeqCst);
            self.start_fresh_turn(dispatch).await
        }

        async fn start_bound_turn(
            &self,
            _session: crate::AiOpenedProviderSession,
            dispatch: AiCodexAppServerTurnDispatch,
        ) -> Result<ProviderEventStream, ProviderError> {
            self.counters.bound_turns.fetch_add(1, Ordering::SeqCst);
            self.start_fresh_turn(dispatch).await
        }

        async fn start_bound_dynamic_turn(
            &self,
            _session: crate::AiOpenedProviderSession,
            dispatch: AiCodexAppServerTurnDispatch,
            responder: Arc<dyn ProviderDynamicToolResponder>,
        ) -> Result<ProviderEventStream, ProviderError> {
            self.counters.bound_turns.fetch_add(1, Ordering::SeqCst);
            self.start_dynamic_turn(dispatch, responder).await
        }

        async fn start_retained_dynamic_turn(
            &self,
            _session: crate::AiOpenedProviderSession,
            dispatch: AiCodexAppServerTurnDispatch,
            responder: Arc<dyn ProviderDynamicToolResponder>,
        ) -> Result<ProviderEventStream, ProviderError> {
            self.counters.retained_turns.fetch_add(1, Ordering::SeqCst);
            self.start_dynamic_turn(dispatch, responder).await
        }

        async fn delete_thread(
            &self,
            cursor: &crate::AiProviderSessionCursor,
        ) -> Result<(), ProviderError> {
            if cursor.kind() != "codex.app_server.thread.v2"
                || cursor.expose_to_provider_adapter() != "thread-retained-test"
            {
                return Err(ProviderError::Rejected);
            }
            self.counters.deleted_threads.fetch_add(1, Ordering::SeqCst);
            if self.counters.delete_fails.load(Ordering::SeqCst) {
                return Err(ProviderError::Rejected);
            }
            Ok(())
        }

        async fn confirm_thread_absent(
            &self,
            cursor: &crate::AiProviderSessionCursor,
        ) -> Result<(), ProviderError> {
            if cursor.kind() != "codex.app_server.thread.v2"
                || cursor.expose_to_provider_adapter() != "thread-retained-test"
            {
                return Err(ProviderError::Rejected);
            }
            self.counters
                .absence_confirmations
                .fetch_add(1, Ordering::SeqCst);
            if self.counters.absence_confirmed.load(Ordering::SeqCst) {
                Ok(())
            } else {
                Err(ProviderError::Rejected)
            }
        }

        async fn interrupt(&self) -> Result<(), ProviderError> {
            self.counters.interrupts.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn shutdown(&self, _reason: AiProviderRunCloseReason) -> Result<(), ProviderError> {
            self.counters.shutdowns.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    fn binding_for_owner(owner: u8) -> AiProviderRunBinding {
        AiProviderRunBinding::new_for_principal_reference(
            AiSessionId::new(),
            AiRunId::new(),
            Uuid::new_v4(),
            1,
            &principal_reference_for_owner(owner),
        )
        .expect("test binding should validate")
    }

    fn binding() -> AiProviderRunBinding {
        binding_for_owner(1)
    }

    fn principal_reference() -> PrincipalReference {
        principal_reference_for_owner(1)
    }

    fn principal_reference_for_owner(owner: u8) -> PrincipalReference {
        AuthPrincipal::from(
            AuthUser::new(format!("codex-provider-test-{owner}"), Uuid::new_v4())
                .with_session(SessionContext::default())
                .with_token_claims(AccessTokenMetadata {
                    expires_at: Some(
                        time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap(),
                    ),
                    ..AccessTokenMetadata::default()
                }),
        )
        .reference()
    }

    fn opened_session(
        binding: AiProviderRunBinding,
        registration: &AiCodexAppServerRegistration,
        cursor: crate::AiProviderSessionCursor,
    ) -> crate::AiOpenedProviderSession {
        opened_session_with_effort(
            binding,
            registration,
            cursor,
            ModelReasoningEffort::Unspecified,
        )
    }

    fn opened_session_with_effort(
        binding: AiProviderRunBinding,
        registration: &AiCodexAppServerRegistration,
        cursor: crate::AiProviderSessionCursor,
        reasoning_effort: ModelReasoningEffort,
    ) -> crate::AiOpenedProviderSession {
        let descriptor = crate::AiProviderSessionDescriptor::new(
            ProviderKind::LocalHarness,
            registration.provider_profile_id(),
            registration.logical_model(),
            registration
                .provider_session_fingerprint(reasoning_effort)
                .expect("selected effort should be admitted"),
            registration.protocol_version(),
            "d".repeat(64),
        )
        .expect("provider-session descriptor should validate");
        opened_session_with_descriptor(binding, cursor, descriptor)
    }

    fn opened_session_with_descriptor(
        binding: AiProviderRunBinding,
        cursor: crate::AiProviderSessionCursor,
        descriptor: crate::AiProviderSessionDescriptor,
    ) -> crate::AiOpenedProviderSession {
        let claim = crate::AiProviderSessionClaim {
            binding_id: Uuid::new_v4(),
            session_id: binding.session_id(),
            run_id: binding.run_id(),
            attempt_id: binding.attempt_id(),
            run_lease_generation: binding.lease_generation(),
            binding_claim_generation: 1,
            binding_row_version: 1,
            claim_expires_at: time::OffsetDateTime::now_utc() + time::Duration::minutes(1),
            through_message_sequence: 0,
            transcript_fingerprint: "c".repeat(64),
            principal_reference: principal_reference(),
            descriptor,
        };
        crate::AiOpenedProviderSession::new(claim, cursor)
    }

    fn registration(version: &str) -> Arc<AiCodexAppServerRegistration> {
        Arc::new(
            AiCodexAppServerRegistration::new(
                "profile-1",
                "model-1",
                "a".repeat(64),
                version,
                "sandbox-empty",
                AI_CODEX_APP_SERVER_PROTOCOL_V2,
            )
            .expect("test registration should validate")
            .with_bootstrap_instructions(trusted_bootstrap()),
        )
    }

    fn dynamic_registration(version: &str) -> Arc<AiCodexAppServerRegistration> {
        let profile = AiCodexAppServerLaunchProfile::experimental_dynamic_tools_only_v1(
            AiCodexAppServerModelToolMode::Direct,
        )
        .expect("direct-tool launch profile should validate");
        Arc::new(
            AiCodexAppServerRegistration::new(
                "profile-1",
                "model-1",
                "a".repeat(64),
                version,
                "sandbox-empty",
                AI_CODEX_APP_SERVER_PROTOCOL_V2,
            )
            .expect("test registration should validate")
            .with_launch_profile(profile),
        )
    }

    fn web_search_registration(version: &str) -> Arc<AiCodexAppServerRegistration> {
        let profile = AiCodexAppServerLaunchProfile::experimental_dynamic_tools_only_v1(
            AiCodexAppServerModelToolMode::Direct,
        )
        .expect("direct-tool launch profile should validate")
        .with_web_search(true);
        Arc::new(
            AiCodexAppServerRegistration::new(
                "profile-1",
                "model-1",
                "a".repeat(64),
                version,
                "sandbox-empty",
                AI_CODEX_APP_SERVER_PROTOCOL_V2,
            )
            .expect("test registration should validate")
            .with_launch_profile(profile),
        )
    }

    fn capability_session_binding(
        registration: &AiCodexAppServerRegistration,
        effort: ModelReasoningEffort,
    ) -> AiProviderCapabilitySessionBinding {
        capability_session_binding_with_mode(
            registration,
            effort,
            crate::AiCapabilityDeliveryMode::FixedBroker,
        )
    }

    fn capability_session_binding_with_mode(
        registration: &AiCodexAppServerRegistration,
        effort: ModelReasoningEffort,
        mode: crate::AiCapabilityDeliveryMode,
    ) -> AiProviderCapabilitySessionBinding {
        AiProviderCapabilitySessionBinding::new(
            mode,
            "c".repeat(64),
            BTreeSet::from([dynamic_tool().fingerprint]),
            "test-fixed-broker-v1",
            registration.logical_model(),
            effort,
            registration
                .provider_session_fingerprint(effort)
                .expect("selected effort should fingerprint"),
        )
        .expect("capability-session binding should validate")
    }

    fn capability_registration(
        effort: ModelReasoningEffort,
    ) -> (
        Arc<AiCodexAppServerRegistration>,
        AiProviderCapabilitySessionBinding,
    ) {
        let base = dynamic_registration("1.0.0");
        let binding = capability_session_binding(&base, effort);
        let registration = Arc::new(
            (*base)
                .clone()
                .with_capability_session_binding(binding.clone())
                .expect("exact capability-session binding should be admitted"),
        );
        (registration, binding)
    }

    fn reasoning_effort_profile() -> ModelReasoningEffortProfile {
        ModelReasoningEffortProfile::new(
            "model-1",
            [
                ModelReasoningEffort::None,
                ModelReasoningEffort::Low,
                ModelReasoningEffort::Medium,
                ModelReasoningEffort::High,
                ModelReasoningEffort::XHigh,
                ModelReasoningEffort::Max,
            ],
            ModelReasoningEffort::Medium,
        )
        .expect("reviewed Codex reasoning-effort profile should validate")
    }

    fn reasoning_registration(
        version: &str,
        dynamic_tools: bool,
    ) -> Arc<AiCodexAppServerRegistration> {
        let registration = if dynamic_tools {
            (*dynamic_registration(version)).clone()
        } else {
            (*registration(version)).clone()
        };
        Arc::new(
            registration
                .with_reasoning_effort_profile(reasoning_effort_profile())
                .expect("exact-model reasoning-effort profile should bind"),
        )
    }

    fn bootstrap_instructions() -> AiCodexAppServerBootstrapInstructions {
        AiCodexAppServerBootstrapInstructions::from_static(&[
            "Use the exact registered application tool when it is required to answer the request.",
        ])
        .expect("test bootstrap should validate")
    }

    fn trusted_bootstrap() -> AiCodexAppServerBootstrapInstructions {
        AiCodexAppServerBootstrapInstructions::from_static(&["trusted"])
            .expect("trusted test bootstrap should validate")
    }

    pub(crate) fn canonical_dynamic_tool_catalog() -> (crate::AiToolCatalog, ModelToolDefinition) {
        let operation_catalog = canonical_tool_surface::graphql_orm_operation_catalog();
        let operation = operation_catalog
            .exposed_operations()
            .find(|operation| {
                operation.category() == GeneratedGraphqlOperationCategory::List
                    && operation.entity_name() == "CodexProfileInventoryRecord"
            })
            .expect("generated inventory list operation should exist");
        let arguments = operation
            .arguments()
            .iter()
            .map(|argument| format!("{}: {}", argument.graphql_name(), argument.graphql_type()))
            .collect::<Vec<_>>()
            .join(", ");
        let (page_argument, page_first, page_info, total_count) = if cfg!(graphql_case_pascal) {
            ("Page", "First", "PageInfo", "TotalCount")
        } else {
            ("page", "first", "pageInfo", "totalCount")
        };
        let sdl = format!(
            r#"
            schema {{ query: Query }}
            type Query {{ {}({arguments}): CodexProfileInventoryRecordConnection! }}
            input CodexProfileInventoryRecordWhereInput {{ id: StringFilter }}
            input CodexProfileInventoryRecordOrderByInput {{ id: SortDirection }}
            input PageInput {{ {page_first}: Int }}
            input StringFilter {{ eq: String }}
            enum SortDirection {{ ASC DESC }}
            type CodexProfileInventoryRecordConnection {{
                nodes: [CodexProfileInventoryRecord!]!
                {page_info}: PageInfo!
            }}
            type PageInfo {{ {total_count}: Int! }}
            type CodexProfileInventoryRecord {{ id: String!, label: String!, internalMarker: String! }}
            "#,
            operation.field_name(),
        );
        let disclosure_rule =
            crate::AiDisclosureRule::exportable(crate::DataClassification::Internal);
        let disclosure = crate::AiDisclosureSchema::new(
            "codex-generated-count-v1",
            crate::AiDisclosureShape::object(
                disclosure_rule,
                [(
                    operation.field_name().to_owned(),
                    crate::AiDisclosureShape::object(
                        disclosure_rule,
                        [(
                            page_info.to_owned(),
                            crate::AiDisclosureShape::object(
                                disclosure_rule,
                                [(
                                    total_count.to_owned(),
                                    crate::AiDisclosureShape::scalar(disclosure_rule),
                                )],
                            ),
                        )],
                    ),
                )],
            ),
        )
        .expect("generated inventory disclosure should validate");
        let profile = crate::AiGraphqlToolProfile::read_only(
            "bounded-count",
            operation.field_name(),
            "Count a bounded set of visible inventory records",
            vec![crate::AiGraphqlSelection::object(
                page_info,
                [crate::AiGraphqlSelection::scalar(total_count)],
            )],
            disclosure,
            4_096,
            2,
        )
        .with_inputs([crate::AiGraphqlProfileInput::integer(
            "Limit",
            "Maximum records to consider",
            true,
            1,
            25,
        )])
        .with_arguments([crate::AiGraphqlArgumentPlan::new(
            page_argument,
            crate::AiGraphqlArgumentValue::object([(
                page_first,
                crate::AiGraphqlArgumentValue::input("Limit"),
            )]),
        )]);
        let mut builder = crate::AiGraphqlToolManifestBuilder::new(
            "canonical-inventory-service",
            crate::GraphqlExecutionTargetId::parse("canonical-inventory-graph")
                .expect("generated inventory target should validate"),
            &sdl,
        )
        .expect("generated inventory manifest builder should validate");
        builder
            .add_generated_profile(profile, operation_catalog, &AdmitCanonicalGeneratedTool)
            .expect("generated inventory profile should compile");
        let manifest = builder
            .build()
            .expect("generated inventory manifest should build");
        let tool_id = manifest.entries[0].descriptor.id.clone();
        let mut catalog = crate::AiToolCatalog::new();
        manifest
            .register_into(
                &sdl,
                &mut catalog,
                operation_catalog,
                &AdmitCanonicalGeneratedTool,
            )
            .expect("generated inventory manifest should register");
        let definition = catalog
            .read_only_model_definition(&tool_id, "inventory_count")
            .expect("catalog should project the generated definition");
        (catalog, definition)
    }

    fn dynamic_tool() -> ModelToolDefinition {
        canonical_dynamic_tool_catalog().1
    }

    fn mixed_read_surface() -> (
        crate::AiToolCatalog,
        ModelToolDefinition,
        ModelToolDefinition,
        Value,
        ModelRequest,
    ) {
        let (mut catalog, static_definition) = canonical_dynamic_tool_catalog();
        let (compiled, _, generated_definition, generated_plan) =
            generated_relational_query_surface();
        catalog
            .register_query_capability_catalog(&compiled)
            .expect("generated query catalogue should join the static catalogue");
        let request = ModelRequest {
            instructions: Vec::new(),
            continuation_mode: ModelContinuationMode::ProviderRetained,
            tools: vec![static_definition.clone(), generated_definition.clone()],
            ..model_request()
        };
        (
            catalog,
            static_definition,
            generated_definition,
            generated_plan,
            request,
        )
    }

    fn mixed_registration() -> Arc<AiCodexAppServerRegistration> {
        Arc::new(
            (*dynamic_registration("1.0.0"))
                .clone()
                .with_bootstrap_instructions(bootstrap_instructions()),
        )
    }

    struct MixedDynamicResponder {
        generated: ModelToolDefinition,
        plan: Value,
    }

    #[async_trait]
    impl ProviderDynamicToolResponder for MixedDynamicResponder {
        async fn respond(
            &self,
            call: ProviderDynamicToolCall,
        ) -> Result<ProviderDynamicToolResult, ProviderError> {
            if call.tool_id() == self.generated.tool_id
                && call.tool_fingerprint() == self.generated.fingerprint
                && call.arguments() == &self.plan
            {
                return ProviderDynamicToolResult::new(&call, json!({"ok": true}));
            }
            let expected = dynamic_tool();
            if call.tool_id() == expected.tool_id
                && call.tool_fingerprint() == expected.fingerprint
                && call.arguments() == &json!({"Limit": 3})
            {
                return ProviderDynamicToolResult::new(&call, json!({"count": 3}));
            }
            Err(ProviderError::Rejected)
        }
    }

    struct FakeDynamicResponder;

    #[async_trait]
    impl ProviderDynamicToolResponder for FakeDynamicResponder {
        async fn respond(
            &self,
            call: ProviderDynamicToolCall,
        ) -> Result<ProviderDynamicToolResult, ProviderError> {
            let expected = dynamic_tool();
            if call.response_id() != "turn-dynamic-1"
                || call.call_id() != "call-dynamic-1"
                || call.tool_id() != expected.tool_id
                || call.provider_name() != expected.provider_name
                || call.tool_fingerprint() != expected.fingerprint
                || call.arguments() != &json!({"Limit": 3})
            {
                return Err(ProviderError::Rejected);
            }
            ProviderDynamicToolResult::new(&call, json!({"count": 3}))
        }
    }

    struct LiveDynamicResponder;

    #[async_trait]
    impl ProviderDynamicToolResponder for LiveDynamicResponder {
        async fn respond(
            &self,
            call: ProviderDynamicToolCall,
        ) -> Result<ProviderDynamicToolResult, ProviderError> {
            let expected = dynamic_tool();
            if call.tool_id() != expected.tool_id
                || call.provider_name() != expected.provider_name
                || call.tool_fingerprint() != expected.fingerprint
                || call.arguments() != &json!({"Limit": 3})
            {
                return Err(ProviderError::Rejected);
            }
            ProviderDynamicToolResult::new(&call, json!({"count": 3}))
        }
    }

    #[test]
    fn registration_binds_supported_protocol_and_all_immutable_identity_members() {
        let first = registration("1.0.0");
        let same = registration("1.0.0");
        let changed = registration("2.0.0");
        assert_eq!(first.identity(), same.identity());
        assert_ne!(first.identity(), changed.identity());
        assert_ne!(first.identity(), dynamic_registration("1.0.0").identity());
        assert!(matches!(
            AiCodexAppServerRegistration::new(
                "profile-1",
                "model-1",
                "a".repeat(64),
                "1.0.0",
                "sandbox-empty",
                "future-protocol",
            ),
            Err(ProviderError::InvalidConfiguration(_))
        ));
    }

    #[test]
    fn reasoning_effort_profile_and_session_fingerprints_are_registration_frozen() {
        let baseline = registration("1.0.0");
        let reviewed = reasoning_registration("1.0.0", false);
        assert_ne!(baseline.identity(), reviewed.identity());
        let profile = reviewed
            .reasoning_effort_profile()
            .expect("reasoning-effort profile should be registered");
        assert_eq!(profile.model(), "model-1");
        assert_eq!(profile.default(), ModelReasoningEffort::Medium);
        assert_eq!(profile.supported().len(), 6);

        let efforts = [
            ModelReasoningEffort::Unspecified,
            ModelReasoningEffort::None,
            ModelReasoningEffort::Low,
            ModelReasoningEffort::Medium,
            ModelReasoningEffort::High,
            ModelReasoningEffort::XHigh,
            ModelReasoningEffort::Max,
        ];
        let fingerprints = efforts
            .into_iter()
            .map(|effort| {
                reviewed
                    .provider_session_fingerprint(effort)
                    .expect("every reviewed effort should fingerprint")
            })
            .collect::<BTreeSet<_>>();
        assert_eq!(fingerprints.len(), efforts.len());
        let subset = ModelReasoningEffortProfile::new(
            "model-1",
            [ModelReasoningEffort::Low, ModelReasoningEffort::Medium],
            ModelReasoningEffort::Medium,
        )
        .expect("Codex subset should validate");
        let subset_registration = (*registration("1.0.0"))
            .clone()
            .with_reasoning_effort_profile(subset)
            .expect("exact-model subset should bind");
        assert!(
            subset_registration
                .provider_session_fingerprint(ModelReasoningEffort::Low)
                .is_ok()
        );
        assert!(matches!(
            subset_registration.provider_session_fingerprint(ModelReasoningEffort::High),
            Err(ProviderError::Unsupported)
        ));
        let wrong_model = ModelReasoningEffortProfile::new(
            "other-model",
            [ModelReasoningEffort::Medium],
            ModelReasoningEffort::Medium,
        )
        .expect("standalone profile should validate");
        assert!(matches!(
            (*registration("1.0.0"))
                .clone()
                .with_reasoning_effort_profile(wrong_model),
            Err(ProviderError::InvalidConfiguration(_))
        ));
    }

    #[test]
    fn guarded_source_delivery_changes_identity_and_invalidates_old_capability_binding() {
        let base = dynamic_registration("1.0.0");
        let legacy_identity = base.identity().to_owned();
        let legacy_binding = capability_session_binding(&base, ModelReasoningEffort::Unspecified);
        let admitted = (*base)
            .clone()
            .with_capability_session_binding(legacy_binding.clone())
            .unwrap();
        assert_eq!(admitted.identity(), legacy_identity);
        let guarded = admitted.with_guarded_tool_result_source_delivery();
        assert_ne!(guarded.identity(), legacy_identity);
        assert!(!guarded.admits_provider_session_fingerprint(legacy_binding.fingerprint()));
        assert!(
            guarded
                .clone()
                .with_capability_session_binding(legacy_binding)
                .is_err()
        );
        let new_binding = capability_session_binding(&guarded, ModelReasoningEffort::Unspecified);
        assert!(guarded.with_capability_session_binding(new_binding).is_ok());
    }

    #[test]
    fn legacy_dynamic_factory_refuses_protected_source_capability() {
        let counters = Arc::new(Counters::new());
        let reviewed = (*dynamic_registration("1.0.0"))
            .clone()
            .with_guarded_tool_result_source_delivery();
        let provider = Arc::new(AiCodexAppServerProvider::new(
            Arc::new(reviewed),
            pool(counters.clone(), 1, 2),
        ));
        assert!(provider.capabilities().custom_tools);
        assert!(!provider.supports_tool_result_source_delivery());
        assert!(!provider.supports_tool_result_images());
        assert_eq!(counters.launches.load(Ordering::SeqCst), 0);
        assert_eq!(counters.turns.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn capability_session_admission_validates_the_embedded_registration_identity() {
        let base = dynamic_registration("1.0.0");
        let identity = base.identity().to_owned();
        let binding = capability_session_binding(&base, ModelReasoningEffort::Unspecified);
        let admitted = (*base)
            .clone()
            .with_capability_session_binding(binding.clone())
            .expect("exact binding should be admitted");
        assert_eq!(admitted.identity(), identity);
        assert!(admitted.admits_provider_session_fingerprint(binding.fingerprint()));
        assert!(admitted.admits_provider_session_effort(
            binding.fingerprint(),
            ModelReasoningEffort::Unspecified,
        ));
        let changed = admitted.with_bootstrap_instructions(trusted_bootstrap());
        assert!(!changed.admits_provider_session_fingerprint(binding.fingerprint()));

        let eager = capability_session_binding_with_mode(
            &base,
            ModelReasoningEffort::Unspecified,
            crate::AiCapabilityDeliveryMode::EagerExact,
        );
        let eager_registration = (*base)
            .clone()
            .with_capability_session_binding(eager.clone())
            .expect("a frozen eager direct-tool binding should be admitted");
        assert!(eager_registration.admits_provider_session_effort(
            eager.fingerprint(),
            ModelReasoningEffort::Unspecified,
        ));

        let wrong_identity = AiProviderCapabilitySessionBinding::new(
            crate::AiCapabilityDeliveryMode::FixedBroker,
            "c".repeat(64),
            binding.static_bootstrap_tool_fingerprints().clone(),
            binding.provider_projection_version(),
            binding.model(),
            binding.reasoning_effort(),
            "f".repeat(64),
        )
        .expect("synthetic mismatched binding should be structurally valid");
        assert!(matches!(
            (*base)
                .clone()
                .with_capability_session_binding(wrong_identity),
            Err(ProviderError::InvalidConfiguration(_))
        ));

        let wrong_model = AiProviderCapabilitySessionBinding::new(
            crate::AiCapabilityDeliveryMode::FixedBroker,
            "c".repeat(64),
            binding.static_bootstrap_tool_fingerprints().clone(),
            binding.provider_projection_version(),
            "other-model",
            binding.reasoning_effort(),
            binding.registration_identity(),
        )
        .expect("synthetic mismatched binding should be structurally valid");
        assert!(matches!(
            (*base).clone().with_capability_session_binding(wrong_model),
            Err(ProviderError::InvalidConfiguration(_))
        ));
    }

    #[test]
    fn protocol_authors_only_the_closed_turn_start_effort_field() {
        let efforts = [
            ModelReasoningEffort::Unspecified,
            ModelReasoningEffort::None,
            ModelReasoningEffort::Low,
            ModelReasoningEffort::Medium,
            ModelReasoningEffort::High,
            ModelReasoningEffort::XHigh,
            ModelReasoningEffort::Max,
            ModelReasoningEffort::Ultra,
        ];
        for effort in efforts {
            let bootstrap = AiCodexAppServerBootstrapInstructions::disabled();
            let mut actor = initialized_protocol_actor();
            let create: Value = serde_json::from_slice(
                &actor
                    .start_persistent_empty_thread("model-1", effort, &bootstrap, &[])
                    .expect("empty thread should encode"),
            )
            .expect("thread frame should be JSON");
            assert!(create.pointer("/params/effort").is_none());
            actor
                .accept(br#"{"id":2,"result":{"thread":{"id":"thread-effort"}}}"#)
                .expect("thread response should bind");
            actor
                .accept(&thread_started_notification("thread-effort"))
                .expect("thread notification should bind");
            let mut input = turn();
            input.instructions.clear();
            input.reasoning_effort = effort;
            let start: Value = serde_json::from_slice(
                &actor
                    .start_turn("thread-effort", &input)
                    .expect("admitted effort should encode"),
            )
            .expect("turn frame should be JSON");
            assert_eq!(
                start.pointer("/params/effort").and_then(Value::as_str),
                effort.wire_value()
            );
            assert!(start.pointer("/params/reasoningEffort").is_none());
            assert_eq!(start.pointer("/params/summary"), Some(&json!("none")));
        }
    }

    #[test]
    fn successive_stateless_threads_scope_effort_to_each_exact_thread() {
        let mut actor = initialized_protocol_actor();
        let mut first = turn();
        first.reasoning_effort = ModelReasoningEffort::High;
        actor
            .start_fresh_thread(&first)
            .expect("first stateless thread should start");
        actor
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-stateless-1"}}}"#)
            .expect("first thread response should bind");
        actor
            .accept(&thread_started_notification("thread-stateless-1"))
            .expect("first thread notification should bind");
        let first_turn: Value = serde_json::from_slice(
            &actor
                .start_turn("thread-stateless-1", &first)
                .expect("first stateless turn should start"),
        )
        .expect("first turn frame should be JSON");
        assert_eq!(first_turn.pointer("/params/effort"), Some(&json!("high")));
        actor
            .accept(br#"{"id":3,"result":{"turn":{"id":"turn-stateless-1"}}}"#)
            .expect("first turn response should bind");
        actor
            .accept(&turn_started_notification(
                "thread-stateless-1",
                "turn-stateless-1",
            ))
            .expect("first turn notification should bind");
        actor
            .accept(&turn_completed_notification(
                "thread-stateless-1",
                "turn-stateless-1",
            ))
            .expect("first stateless turn should complete");

        let mut second = turn();
        second.reasoning_effort = ModelReasoningEffort::Max;
        actor
            .start_fresh_thread(&second)
            .expect("a new stateless thread may select a new admitted effort");
        actor
            .accept(br#"{"id":4,"result":{"thread":{"id":"thread-stateless-2"}}}"#)
            .expect("second thread response should bind");
        actor
            .accept(&thread_started_notification("thread-stateless-2"))
            .expect("second thread notification should bind");
        let second_turn: Value = serde_json::from_slice(
            &actor
                .start_turn("thread-stateless-2", &second)
                .expect("second stateless turn should start"),
        )
        .expect("second turn frame should be JSON");
        assert_eq!(second_turn.pointer("/params/effort"), Some(&json!("max")));
    }

    #[test]
    fn retained_dynamic_create_resume_and_continuation_preserve_exact_effort() {
        let bootstrap = AiCodexAppServerBootstrapInstructions::disabled();
        let mut request = dynamic_model_request();
        request.reasoning_effort = ModelReasoningEffort::Medium;
        let input =
            AiCodexAppServerTurnInput::try_from_retained_dynamic_request(request, &bootstrap)
                .expect("retained dynamic input should validate");
        let mut actor = initialized_protocol_actor();
        actor
            .start_persistent_empty_thread(
                "model-1",
                ModelReasoningEffort::Medium,
                &bootstrap,
                input.tools(),
            )
            .expect("dynamic empty thread should encode");
        actor
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-effort"}}}"#)
            .expect("thread response should bind");
        actor
            .accept(&thread_started_notification("thread-effort"))
            .expect("thread notification should bind");
        let first: Value = serde_json::from_slice(
            &actor
                .start_turn("thread-effort", &input)
                .expect("newly bound first turn should preserve effort"),
        )
        .expect("turn frame should be JSON");
        assert_eq!(first.pointer("/params/effort"), Some(&json!("medium")));
        actor
            .accept(br#"{"id":3,"result":{"turn":{"id":"turn-effort-1"}}}"#)
            .expect("turn response should bind");
        actor
            .accept(&turn_started_notification("thread-effort", "turn-effort-1"))
            .expect("turn notification should bind");
        actor
            .accept(&turn_completed_notification(
                "thread-effort",
                "turn-effort-1",
            ))
            .expect("first turn should complete");

        let cursor =
            crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-effort")
                .expect("retained cursor should validate");
        let mut substituted = input.clone();
        substituted.reasoning_effort = ModelReasoningEffort::High;
        assert!(matches!(
            actor.resume_thread(&cursor, &substituted),
            Err(ProviderError::Rejected)
        ));
        actor
            .resume_thread(&cursor, &input)
            .expect("exact effort should resume");
        actor
            .accept(br#"{"id":4,"result":{"thread":{"id":"thread-effort"}}}"#)
            .expect("resume response should bind");
        actor
            .accept(&thread_started_notification("thread-effort"))
            .expect("resume notification should bind");
        let continuation: Value = serde_json::from_slice(
            &actor
                .start_turn("thread-effort", &input)
                .expect("dynamic continuation should preserve effort"),
        )
        .expect("continuation frame should be JSON");
        assert_eq!(
            continuation.pointer("/params/effort"),
            Some(&json!("medium"))
        );
        assert_eq!(
            continuation.pointer("/params/environments"),
            Some(&json!([]))
        );
    }

    #[test]
    fn retained_dynamic_readiness_probe_is_bootstrap_and_surface_bound() {
        let bootstrap = bootstrap_instructions();
        let tool = dynamic_tool();
        let input = AiCodexAppServerTurnInput::retained_dynamic_tool_readiness_probe(
            "model-1",
            &bootstrap,
            "Call the named readiness tool exactly once.",
            vec![tool.clone()],
            tool.tool_id.clone(),
            ModelReasoningEffort::Medium,
            128,
        )
        .expect("readiness input should validate");

        assert_eq!(input.model(), "model-1");
        assert_eq!(
            input.input(),
            &["Call the named readiness tool exactly once.".to_owned()]
        );
        assert_eq!(input.instructions(), bootstrap.blocks.as_slice());
        assert_eq!(input.tools(), &[tool]);
        assert_eq!(
            input.retained_bootstrap_fingerprint.as_deref(),
            Some(bootstrap.fingerprint())
        );
        assert_eq!(input.reasoning_effort(), ModelReasoningEffort::Medium);
        assert_eq!(input.maximum_output_tokens(), 128);

        assert!(matches!(
            AiCodexAppServerTurnInput::retained_dynamic_tool_readiness_probe(
                "model-1",
                &bootstrap,
                "Call the named readiness tool exactly once.",
                Vec::new(),
                "missing.tool",
                ModelReasoningEffort::Medium,
                128,
            ),
            Err(ProviderError::InvalidRequest)
        ));
    }

    // Wire proof only: the coordinator owns preparation, egress, and approval persistence.
    fn actor_after_native_control_replies() -> (AiCodexAppServerProtocolActor, String) {
        let tool = dynamic_tool();
        let input =
            AiCodexAppServerTurnInput::try_from_dynamic_request(dynamic_model_request()).unwrap();
        let mut actor = initialized_protocol_actor();
        let thread = start_bound_dynamic_thread(&mut actor, std::slice::from_ref(&tool));
        start_bound_dynamic_turn(&mut actor, &thread, &input, "turn-controls", 3);
        for (index, kind) in [
            crate::AiNativeToolControlKind::ApprovalPending,
            crate::AiNativeToolControlKind::ConsequentialCallsPaused,
        ]
        .into_iter()
        .enumerate()
        {
            let id = 100 + index as u64;
            let call_id = format!("control-{index}");
            let mut item = json!({"type":"dynamicToolCall","id":call_id,
                "arguments":{"Limit":3},"namespace":null,"tool":tool.provider_name,
                "status":"inProgress"});
            actor
                .accept(&lifecycle_notification(
                    "item/started",
                    json!({
                        "threadId":thread,"turnId":"turn-controls","startedAtMs":1,"item":item
                    }),
                ))
                .unwrap();
            let frame = serde_json::to_vec(&json!({"id":id,"method":"item/tool/call","params":{
                "threadId":thread,"turnId":"turn-controls","callId":call_id,
                "namespace":null,"tool":tool.provider_name,"arguments":{"Limit":3}
            }}))
            .unwrap();
            let AiCodexAppServerInbound::DynamicToolCall { call, .. } =
                actor.accept(&frame).unwrap()
            else {
                panic!("expected the exact offered callback")
            };
            let value = kind.model_value();
            let result = ProviderDynamicToolResult::new(&call, value.clone()).unwrap();
            let response: Value =
                serde_json::from_slice(&actor.dynamic_tool_response(id, &result).unwrap()).unwrap();
            assert_eq!(response["id"], id);
            assert_eq!(response["result"]["success"], true);
            let content = response["result"]["contentItems"].clone();
            let decoded: Value =
                serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(decoded, value);
            assert_eq!(decoded["effectExecuted"], false);
            assert_eq!(decoded["retryAllowed"], false);
            item["status"] = json!("completed");
            item["success"] = json!(true);
            item["contentItems"] = content;
            actor
                .accept(&lifecycle_notification(
                    "item/completed",
                    json!({
                        "threadId":thread,"turnId":"turn-controls","completedAtMs":2,"item":item
                    }),
                ))
                .unwrap();
            assert!(actor.dynamic_tool_response(id, &result).is_err());
            assert!(
                actor.accept(&frame).is_err(),
                "control replies never authorize replay"
            );
        }
        (actor, thread)
    }

    #[test]
    fn native_approval_control_wire_replies_allow_only_normal_settlement() {
        let (mut actor, thread) = actor_after_native_control_replies();
        for (method, timestamp) in [
            ("item/started", "startedAtMs"),
            ("item/completed", "completedAtMs"),
        ] {
            let mut params = json!({"threadId":thread,"turnId":"turn-controls",
                "item":{"id":"pending-message","type":"agentMessage","text":"Awaiting approval."}});
            params[timestamp] = json!(3);
            actor
                .accept(&lifecycle_notification(method, params))
                .unwrap();
        }
        actor
            .accept(&token_usage_notification(&thread, "turn-controls"))
            .unwrap();
        actor
            .accept(&turn_completed_notification(&thread, "turn-controls"))
            .unwrap();
        assert!(actor.active_turn_id.is_none());
    }

    fn sleep_notification(thread: &str, method: &str, duration: Value) -> Vec<u8> {
        let timestamp = if method == "item/started" {
            "startedAtMs"
        } else {
            "completedAtMs"
        };
        let mut params = json!({"threadId":thread,"turnId":"turn-controls",
            "item":{"id":"sleep-one","type":"sleep","durationMs":duration}});
        params[timestamp] = json!(3);
        lifecycle_notification(method, params)
    }

    #[test]
    fn native_sleep_after_approval_receipt_allows_settlement_without_execution() {
        let (mut actor, thread) = actor_after_native_control_replies();
        for method in ["item/started", "item/completed"] {
            assert!(matches!(
                actor
                    .accept(&sleep_notification(&thread, method, json!(1000)))
                    .unwrap(),
                AiCodexAppServerInbound::Notification { .. }
            ));
        }
        actor
            .accept(&token_usage_notification(&thread, "turn-controls"))
            .unwrap();
        actor
            .accept(&turn_completed_notification(&thread, "turn-controls"))
            .unwrap();
        assert!(actor.active_turn_id.is_none());
        assert!(!actor.started_items.values().any(|kind| kind == "sleep"));
        assert!(actor.pending_dynamic_requests.is_empty());
    }

    #[test]
    fn native_sleep_rejects_malformed_duration_and_extra_payloads() {
        for duration in [
            Value::Null,
            json!(-1),
            json!(1.5),
            json!("1000"),
            json!({}),
            json!(1e30),
        ] {
            let (mut actor, thread) = actor_after_native_control_replies();
            assert!(
                actor
                    .accept(&sleep_notification(&thread, "item/started", duration))
                    .is_err()
            );
            assert!(!actor.started_items.values().any(|kind| kind == "sleep"));
        }
        for extra in ["command", "content", "arguments", "tool"] {
            let (mut actor, thread) = actor_after_native_control_replies();
            let mut frame: Value =
                serde_json::from_slice(&sleep_notification(&thread, "item/started", json!(1000)))
                    .unwrap();
            frame["params"]["item"][extra] = json!("must-not-cross-boundary");
            assert!(actor.accept(&serde_json::to_vec(&frame).unwrap()).is_err());
        }
    }

    #[test]
    fn native_sleep_requires_exact_turn_timestamp_and_matching_completion() {
        for path in [
            "/params/threadId",
            "/params/turnId",
            "/params/startedAtMs",
            "/params/item/id",
        ] {
            let (mut actor, thread) = actor_after_native_control_replies();
            let mut frame: Value =
                serde_json::from_slice(&sleep_notification(&thread, "item/started", json!(1000)))
                    .unwrap();
            *frame.pointer_mut(path).unwrap() = if path.ends_with("startedAtMs") {
                json!(0)
            } else if path.ends_with("item/id") {
                json!("")
            } else {
                json!("wrong-correlation")
            };
            assert!(actor.accept(&serde_json::to_vec(&frame).unwrap()).is_err());
        }
        let (mut actor, thread) = actor_after_native_control_replies();
        assert!(
            actor
                .accept(&sleep_notification(&thread, "item/completed", json!(1000)))
                .is_err()
        );
        let start = sleep_notification(&thread, "item/started", json!(1000));
        actor.accept(&start).unwrap();
        assert!(actor.accept(&start).is_err());
        // The documented metadata may differ at completion; only item/turn
        // identity binds the lifecycle, never a model-authored duration.
        actor
            .accept(&sleep_notification(&thread, "item/completed", json!(2000)))
            .unwrap();
        assert!(
            actor
                .accept(&sleep_notification(&thread, "item/completed", json!(1000)))
                .is_err()
        );
        assert!(actor.accept(&start).is_err());
    }

    #[test]
    fn native_sleep_retains_frame_and_lifecycle_bounds_and_no_server_requests() {
        let (mut actor, thread) = actor_after_native_control_replies();
        let frame = sleep_notification(&thread, "item/started", json!(1000));
        actor.maximum_frame_bytes = frame.len() - 1;
        assert!(actor.accept(&frame).is_err());
        actor.maximum_frame_bytes = MAXIMUM_FRAME_BYTES;
        actor.accepted_item_lifecycle_starts = MAXIMUM_TEXT_BLOCKS;
        assert!(actor.accept(&frame).is_err());
        let (mut actor, thread) = actor_after_native_control_replies();
        let mut frame: Value =
            serde_json::from_slice(&sleep_notification(&thread, "item/started", json!(1000)))
                .unwrap();
        frame["id"] = json!(900);
        assert!(actor.accept(&serde_json::to_vec(&frame).unwrap()).is_err());
    }

    #[tokio::test]
    async fn native_sleep_notification_cannot_extend_absolute_turn_deadline() {
        let counters = Arc::new(Counters::new());
        let pool = pool(counters.clone(), 1, 2);
        let binding = binding();
        let entry = pool.entry(binding, registration("1.0.0")).await.unwrap();
        entry.turn_active.store(true, Ordering::Release);
        let (mut actor, thread) = actor_after_native_control_replies();
        let source: ProviderEventStream = Box::pin(async_stream::try_stream! {
            actor.accept(&sleep_notification(&thread, "item/started", json!(u64::MAX)))?;
            // Real process adapters ignore the validated display notification
            // and remain pending until provider output or the outer deadline.
            std::future::pending::<()>().await;
            yield ProviderEvent::ResponseCompleted { response_id: None };
        });
        let mut guarded = pool
            .guard_turn_stream(
                binding,
                entry,
                tokio::time::Instant::now() + Duration::from_millis(20),
                source,
            )
            .unwrap();
        let outcome = tokio::time::timeout(Duration::from_secs(1), guarded.next())
            .await
            .unwrap();
        assert!(matches!(
            outcome,
            Some(Err(ProviderError::Classified(
                AiProviderFailureCategory::Timeout
            )))
        ));
        assert!(pool.inner.entries.lock().await.is_empty());
        assert_eq!(counters.shutdowns.load(Ordering::SeqCst), 1);
        // The yielded error stream still owns its guard until the caller drops
        // it; final kill-on-drop follows the ordinary adapter lifetime.
        drop(guarded);
        assert_eq!(counters.kills.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn native_sleep_does_not_grant_completion_or_block_exact_interruption() {
        let (mut actor, thread) = actor_after_native_control_replies();
        // The schema's full u64 metadata range does not extend the external
        // absolute turn deadline or cause a host-side sleep.
        actor
            .accept(&sleep_notification(
                &thread,
                "item/started",
                json!(u64::MAX),
            ))
            .unwrap();
        assert!(
            actor
                .accept(&turn_completed_notification(&thread, "turn-controls"))
                .is_err()
        );
        let interrupted: Value =
            serde_json::from_slice(&actor.interrupt_turn(&thread, "turn-controls").unwrap())
                .unwrap();
        assert_eq!(interrupted["method"], "turn/interrupt");
        assert_eq!(interrupted["params"]["turnId"], "turn-controls");
        let mut finished: Value =
            serde_json::from_slice(&turn_completed_notification(&thread, "turn-controls")).unwrap();
        finished["params"]["turn"]["status"] = json!("interrupted");
        actor
            .accept(&serde_json::to_vec(&finished).unwrap())
            .unwrap();
        assert!(actor.active_turn_id.is_none());
        assert!(!actor.started_items.values().any(|kind| kind == "sleep"));
    }

    #[test]
    fn native_approval_control_wire_reply_does_not_admit_unreviewed_items() {
        // Names are from installed Codex 0.156.1's generated ThreadItem schema.
        // Schema presence alone never grants these native capabilities.
        for kind in [
            "hookPrompt",
            "functionCallOutput",
            "subAgentActivity",
            "imageView",
            "imageGeneration",
            "enteredReviewMode",
            "exitedReviewMode",
            "unknownCanary",
        ] {
            let (mut actor, thread) = actor_after_native_control_replies();
            assert!(
                actor
                    .accept(&lifecycle_notification(
                        "item/started",
                        json!({
                            "threadId":thread,"turnId":"turn-controls","startedAtMs":3,
                            "item":{"id":"unreviewed","type":kind}
                        })
                    ))
                    .is_err(),
                "unreviewed item {kind} must remain rejected after a no-effect reply"
            );
            assert!(actor.active_turn_id.is_some());
        }
    }

    #[test]
    fn schema_invalid_dynamic_request_can_be_corrected_in_the_same_turn() {
        let tool = dynamic_tool();
        let bootstrap = AiCodexAppServerBootstrapInstructions::disabled();
        let input = AiCodexAppServerTurnInput::retained_dynamic_tool_readiness_probe(
            "model-1",
            &bootstrap,
            "Call the supplied count tool.",
            vec![tool.clone()],
            tool.tool_id.clone(),
            ModelReasoningEffort::Unspecified,
            128,
        )
        .unwrap();
        let mut actor = initialized_protocol_actor();
        let thread_id = start_bound_dynamic_thread(&mut actor, std::slice::from_ref(&tool));
        start_bound_dynamic_turn(&mut actor, &thread_id, &input, "turn-correction", 3);
        for (request_id, arguments, invalid) in [
            (10, json!({"Limit":"wrong-type"}), true),
            (11, json!({"Limit":3}), false),
        ] {
            let call_id = format!("call-{request_id}");
            let item = json!({"arguments":arguments,"id":call_id,"namespace":null,
                "status":"inProgress","tool":tool.provider_name,"type":"dynamicToolCall"});
            actor
                .accept(&lifecycle_notification(
                    "item/started",
                    json!({
                        "item":item,"startedAtMs":1,"threadId":thread_id,"turnId":"turn-correction"
                    }),
                ))
                .expect("a model mistake in a known lifecycle is not a protocol violation");
            let frame =
                serde_json::to_vec(&json!({"id":request_id,"method":"item/tool/call","params":{
                    "arguments":arguments,"callId":call_id,"namespace":null,"threadId":thread_id,
                    "tool":tool.provider_name,"turnId":"turn-correction"
                }}))
                .unwrap();
            let result = match actor.accept(&frame).unwrap() {
                AiCodexAppServerInbound::InvalidDynamicToolCall { call, .. } if invalid => {
                    assert_eq!(call.rejected_arguments(), &arguments);
                    assert!(!format!("{call:?}").contains("wrong-type"));
                    ProviderDynamicToolResult::persisted(
                        call.call_id().to_owned(),
                        call.tool_id().to_owned(),
                        crate::AiApplicationToolFailureEnvelope::new(
                            crate::AiApplicationToolFailureCode::InvalidArguments,
                        )
                        .to_json(),
                    )
                    .unwrap()
                }
                AiCodexAppServerInbound::DynamicToolCall { call, .. } if !invalid => {
                    ProviderDynamicToolResult::new(&call, json!({"count":3})).unwrap()
                }
                _ => panic!("invalid arguments must never become an executable call"),
            };
            actor.dynamic_tool_response(request_id, &result).unwrap();
            let mut completed = item;
            completed["status"] = json!("completed");
            completed["success"] = json!(true);
            completed["contentItems"] = json!([]);
            actor.accept(&lifecycle_notification("item/completed", json!({
                "item":completed,"completedAtMs":2,"threadId":thread_id,"turnId":"turn-correction"
            }))).unwrap();
            assert!(actor.dynamic_tool_response(request_id, &result).is_err());
            assert!(
                actor.accept(&frame).is_err(),
                "a completed callback cannot be replayed"
            );
        }
    }

    #[test]
    fn retained_dynamic_readiness_response_is_fixed_exact_and_settleable() {
        let bootstrap = AiCodexAppServerBootstrapInstructions::disabled();
        let tool = dynamic_tool();
        let input = AiCodexAppServerTurnInput::retained_dynamic_tool_readiness_probe(
            "model-1",
            &bootstrap,
            "Call inventory_count once with Limit 3.",
            vec![tool.clone()],
            tool.tool_id.clone(),
            ModelReasoningEffort::Unspecified,
            128,
        )
        .expect("readiness input should validate");
        let mut actor = initialized_protocol_actor();
        let thread_id = start_bound_dynamic_thread(&mut actor, std::slice::from_ref(&tool));
        start_bound_dynamic_turn(&mut actor, &thread_id, &input, "turn-readiness-1", 3);

        let started = lifecycle_notification(
            "item/started",
            json!({
                "item": {
                    "arguments": {"Limit": 3},
                    "id": "call-readiness-1",
                    "namespace": null,
                    "status": "inProgress",
                    "tool": "inventory_count",
                    "type": "dynamicToolCall"
                },
                "startedAtMs": 1,
                "threadId": thread_id,
                "turnId": "turn-readiness-1"
            }),
        );
        actor
            .accept(&started)
            .expect("readiness lifecycle should start");
        let request = serde_json::to_vec(&json!({
            "id": 0,
            "method": "item/tool/call",
            "params": {
                "arguments": {"Limit": 3},
                "callId": "call-readiness-1",
                "namespace": null,
                "threadId": thread_id,
                "tool": "inventory_count",
                "turnId": "turn-readiness-1"
            }
        }))
        .expect("readiness call should encode");
        assert!(matches!(
            actor.accept(&request),
            Ok(AiCodexAppServerInbound::DynamicToolCall { request_id: 0, .. })
        ));

        let response = String::from_utf8(
            actor
                .dynamic_tool_readiness_response(0)
                .expect("exact readiness call should receive the fixed response"),
        )
        .expect("readiness response should be UTF-8");
        assert!(response.contains("\\\"ready\\\":true"));
        assert!(!response.contains("count"));
        assert!(matches!(
            actor.dynamic_tool_readiness_response(0),
            Err(ProviderError::Rejected)
        ));

        let completed = lifecycle_notification(
            "item/completed",
            json!({
                "item": {
                    "arguments": {"Limit": 3},
                    "contentItems": [{"type": "inputText", "text": "{\"ready\":true}"}],
                    "durationMs": 2,
                    "id": "call-readiness-1",
                    "namespace": null,
                    "status": "completed",
                    "success": true,
                    "tool": "inventory_count",
                    "type": "dynamicToolCall"
                },
                "completedAtMs": 3,
                "threadId": thread_id,
                "turnId": "turn-readiness-1"
            }),
        );
        actor
            .accept(&completed)
            .expect("fixed readiness result should settle");
        actor
            .accept(&turn_completed_notification(&thread_id, "turn-readiness-1"))
            .expect("readiness turn should complete");
        let cursor = crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", thread_id)
            .expect("readiness cursor should validate");
        actor
            .delete_thread(&cursor)
            .expect("settled readiness thread should be deletable");
    }

    #[test]
    fn retained_bootstrap_is_static_registration_bound_and_active_on_first_turn() {
        let bootstrap = bootstrap_instructions();
        let without_bootstrap = dynamic_registration("1.0.0");
        let with_bootstrap = AiCodexAppServerRegistration::new(
            "profile-1",
            "model-1",
            "a".repeat(64),
            "1.0.0",
            "sandbox-empty",
            AI_CODEX_APP_SERVER_PROTOCOL_V2,
        )
        .expect("registration should validate")
        .with_launch_profile(
            AiCodexAppServerLaunchProfile::experimental_dynamic_tools_only_v1(
                AiCodexAppServerModelToolMode::Direct,
            )
            .expect("direct profile should validate"),
        )
        .with_bootstrap_instructions(bootstrap.clone());
        assert_ne!(without_bootstrap.identity(), with_bootstrap.identity());

        let mut actor = initialized_protocol_actor();
        let frame = actor
            .start_persistent_empty_thread(
                "model-1",
                ModelReasoningEffort::Unspecified,
                &bootstrap,
                &[dynamic_tool()],
            )
            .expect("static bootstrap thread should encode");
        let value: Value = serde_json::from_slice(&frame).expect("frame should be JSON");
        assert_eq!(
            value.pointer("/params/developerInstructions"),
            Some(&Value::String(
                "Use the exact registered application tool when it is required to answer the request."
                    .to_owned(),
            ))
        );
        assert!(value.pointer("/params/input").is_none());
        actor
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-bootstrap"}}}"#)
            .expect("thread response should bind");
        actor
            .accept(&thread_started_notification("thread-bootstrap"))
            .expect("thread notification should bind");

        let mut request = dynamic_model_request();
        request.instructions.clear();
        let input = AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
            request.clone(),
            &bootstrap,
        )
        .expect("registration bootstrap should project into retained input");
        actor
            .start_turn("thread-bootstrap", &input)
            .expect("first bound turn should retain the static bootstrap");

        request.instructions = vec!["request-local replacement".to_owned()];
        assert!(matches!(
            AiCodexAppServerTurnInput::try_from_retained_dynamic_request(request, &bootstrap),
            Err(ProviderError::Rejected)
        ));
        let mut exact_bootstrap = dynamic_model_request();
        exact_bootstrap.instructions = vec![
            "Use the exact registered application tool when it is required to answer the request."
                .to_owned(),
        ];
        AiCodexAppServerTurnInput::try_from_retained_dynamic_request(exact_bootstrap, &bootstrap)
            .expect("an exact registration bootstrap copy is not request-local");
        assert!(AiCodexAppServerBootstrapInstructions::from_static(&["bad\0text"]).is_err());
    }

    #[test]
    fn canonical_generated_schema_projects_closed_bounds_for_codex() {
        let tool = dynamic_tool();
        assert_eq!(
            tool.parameters.pointer("/$schema").and_then(Value::as_str),
            Some("https://json-schema.org/draft/2020-12/schema")
        );
        assert_eq!(
            tool.parameters
                .pointer("/properties/Limit/minimum")
                .and_then(Value::as_i64),
            Some(1)
        );
        assert_eq!(
            tool.parameters
                .pointer("/properties/Limit/maximum")
                .and_then(Value::as_i64),
            Some(25)
        );
        let projected = project_codex_dynamic_tools(std::slice::from_ref(&tool))
            .expect("canonical generated schema should project");
        let schema = &projected.protocol_values[0]["inputSchema"];
        assert!(schema.get("$schema").is_none());
        assert!(schema.pointer("/properties/Limit/minimum").is_none());
        assert!(schema.pointer("/properties/Limit/maximum").is_none());
        let description = schema
            .pointer("/properties/Limit/description")
            .and_then(Value::as_str)
            .expect("Codex projection should preserve constraints semantically");
        assert!(description.contains("minimum 1"));
        assert!(description.contains("maximum 25"));

        let mut reordered = tool.clone();
        reordered.parameters = json!({
            "additionalProperties": false,
            "required": ["Limit"],
            "properties": {
                "Limit": {
                    "maximum": 25,
                    "minimum": 1,
                    "description": "Maximum records to consider",
                    "type": "integer"
                }
            },
            "type": "object",
            "$schema": "https://json-schema.org/draft/2020-12/schema"
        });
        let reordered_projection = project_codex_dynamic_tools(&[reordered])
            .expect("object-key ordering must not alter projection");
        assert_eq!(projected.fingerprints, reordered_projection.fingerprints);

        let mut substituted = tool;
        substituted.fingerprint = "f".repeat(64);
        let substituted_projection = project_codex_dynamic_tools(&[substituted])
            .expect("syntactically valid substituted descriptor should project distinctly");
        assert_ne!(projected.fingerprints, substituted_projection.fingerprints);
    }

    #[test]
    fn fixed_broker_definitions_project_their_nullable_scalar_unions_for_codex() {
        let definitions = crate::capability_broker_definitions();
        assert_eq!(definitions.len(), 5);
        let projected = project_codex_dynamic_tools(&definitions)
            .expect("every crate-authored fixed broker schema should project");
        assert_eq!(projected.protocol_values.len(), 5);
        let describe_type = projected
            .protocol_values
            .iter()
            .find(|tool| tool.get("name") == Some(&json!("graphql_capabilities_describe_type")))
            .expect("describe_type projection should exist");
        assert_eq!(
            describe_type.pointer("/inputSchema/required"),
            Some(&json!(["loadedReference", "type"]))
        );

        let discover = projected
            .protocol_values
            .iter()
            .find(|tool| tool.get("name") == Some(&json!("graphql_capabilities_discover")))
            .expect("discover projection should exist");
        assert_eq!(
            discover.pointer("/inputSchema/properties/namespace/type"),
            Some(&json!(["string", "null"]))
        );
        assert_eq!(
            discover.pointer("/inputSchema/properties/kind/enum"),
            Some(&json!([
                "generated_query",
                "generated_entity",
                "reviewed_static",
                "generated_mutation",
                "generated_subscription",
                null
            ]))
        );

        let execute = projected
            .protocol_values
            .iter()
            .find(|tool| tool.get("name") == Some(&json!("graphql_capabilities_execute")))
            .expect("execute projection should exist");
        assert_eq!(
            execute.pointer("/inputSchema/properties/arguments/items/properties/value/type"),
            Some(&json!(["string", "integer", "number", "boolean", "null"]))
        );
        assert_eq!(
            execute.pointer("/inputSchema/properties/maximumItems/type"),
            Some(&json!(["integer", "null"]))
        );
        assert_eq!(
            execute.pointer("/inputSchema/required"),
            Some(&json!(["loadedReference"]))
        );
        let execute_schema =
            jsonschema::validator_for(&execute["inputSchema"]).expect("projected execute schema");
        assert!(execute_schema.is_valid(&json!({
            "loadedReference": "b".repeat(64),
            "selections": ["records.id"]
        })));
        // A continued page sends only its loaded reference and handle.
        assert!(execute_schema.is_valid(&json!({
            "loadedReference": "b".repeat(64),
            "continuation": "c".repeat(64)
        })));
        assert_eq!(
            execute.pointer("/inputSchema/properties/continuation/type"),
            Some(&json!(["string", "null"]))
        );

        let browse = projected
            .protocol_values
            .iter()
            .find(|tool| tool.get("name") == Some(&json!("graphql_capabilities_browse")))
            .expect("browse projection should exist");
        assert_eq!(
            browse.pointer("/inputSchema/required"),
            Some(&json!(["level"]))
        );
        assert_eq!(
            browse.pointer("/inputSchema/properties/level/enum"),
            Some(&json!(["namespaces", "capabilities", "operations"]))
        );
        assert!(
            execute
                .pointer("/inputSchema/properties/maximumItems/description")
                .and_then(Value::as_str)
                .is_some_and(|description| {
                    description.contains("minimum 1") && description.contains("maximum 10000")
                })
        );
        for tool in &projected.protocol_values {
            jsonschema::validator_for(&tool["inputSchema"])
                .expect("projected fixed broker schema should remain valid JSON Schema");
        }
    }

    #[test]
    fn codex_nullable_scalar_union_projection_rejects_widened_or_malformed_shapes() {
        for malformed in [
            json!({"type": ["null"]}),
            json!({"type": ["string", "integer"]}),
            json!({"type": ["string", "string", "null"]}),
            json!({"type": ["object", "null"]}),
            json!({
                "type": ["string", "null"],
                "properties": {},
                "additionalProperties": false
            }),
            json!({"type": ["boolean", "null"], "minimum": 1}),
            json!({"type": ["integer", "null"], "enum": ["not-an-integer", null]}),
            json!({"type": ["string", "null"], "enum": [false, null]}),
        ] {
            assert!(matches!(
                project_codex_schema_node(&malformed, 0),
                Err(ProviderError::Rejected)
            ));
        }
    }

    #[test]
    fn finite_relational_query_plan_projects_without_generic_schema_passthrough() {
        let tool = ModelToolDefinition {
            tool_id: "inventory.query.records.auto".to_owned(),
            provider_name: "inventory_records".to_owned(),
            fingerprint: "a".repeat(64),
            description: "Read reviewed inventory records.".to_owned(),
            parameters: json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "arguments": {
                        "type": "object",
                        "properties": {
                            "query": {
                                "anyOf": [
                                    { "type": "string", "maxLength": 80 },
                                    { "type": "null" }
                                ]
                            }
                        },
                        "required": [],
                        "additionalProperties": false
                    },
                    "fields": {
                        "type": "array",
                        "items": { "type": "string", "enum": ["id", "name"] },
                        "uniqueItems": true,
                        "maxItems": 2
                    },
                    "relationships": {
                        "type": "object",
                        "properties": {
                            "children": {
                                "type": "object",
                                "properties": {
                                    "fields": {
                                        "type": "array",
                                        "items": { "type": "string", "enum": ["id"] },
                                        "maxItems": 1,
                                        "uniqueItems": true
                                    },
                                    "maximumItems": {
                                        "type": "integer",
                                        "minimum": 1,
                                        "maximum": 25
                                    }
                                },
                                "required": ["fields", "maximumItems"],
                                "additionalProperties": false
                            }
                        },
                        "required": [],
                        "additionalProperties": false
                    }
                },
                "required": ["arguments", "fields", "relationships"],
                "additionalProperties": false
            }),
            strict: true,
            defer_loading: false,
        };
        let projected = project_codex_dynamic_tools(&[tool])
            .expect("finite nested capability schema should project");
        let schema = &projected.protocol_values[0]["inputSchema"];
        assert_eq!(
            schema
                .pointer("/properties/relationships/properties/children/type")
                .and_then(Value::as_str),
            Some("object")
        );
        assert_eq!(
            schema
                .pointer("/properties/fields/items/enum/1")
                .and_then(Value::as_str),
            Some("name")
        );
        assert!(
            schema
                .pointer("/properties/relationships/properties/children/properties/maximumItems/description")
                .and_then(Value::as_str)
                .is_some_and(|description| description.contains("maximum 25"))
        );
        assert!(!schema.to_string().contains("anyOf"));
    }

    fn named_semantic_type(name: &str, nullable: bool) -> GraphqlSemanticTypeRef {
        GraphqlSemanticTypeRef::named(name, GraphqlSemanticTypeKind::Scalar, nullable)
    }

    fn exportable_scalar_field(
        name: &str,
        classification: GraphqlSemanticClassification,
    ) -> GraphqlSemanticFieldMetadata {
        GraphqlSemanticFieldMetadata {
            field_name: name.to_owned(),
            description: format!("Reviewed public {name}."),
            type_ref: named_semantic_type("String", false),
            selectable: true,
            filter_operators: Vec::new(),
            filter_input: None,
            sortable: false,
            groupable: false,
            aggregate_operators: Vec::new(),
            aggregate_value_kind: None,
            relationship: None,
            classification,
            export: GraphqlSemanticExport::Exportable,
            has_field_policy: false,
        }
    }

    fn generated_relational_query_surface() -> (
        crate::AiGraphqlQueryCapabilityCatalog,
        AiToolCatalog,
        ModelToolDefinition,
        Value,
    ) {
        const SDL: &str = r#"
            schema { query: Query }
            type Query { ReadParent(id: ID!): Parent! }
            type Parent {
              id: String!
              name: String!
              children(page: PageInput): ChildConnection!
            }
            type Child { id: String!, label: String! }
            type ChildConnection { edges: [ChildEdge!]!, pageInfo: PageInfo! }
            type ChildEdge { node: Child!, cursor: String! }
            type PageInfo { totalCount: Int!, hasNextPage: Boolean! }
            input PageInput { limit: Int, offset: Int }
        "#;
        let child = GraphqlEntitySemanticMetadata {
            generated_input_members: Vec::new(),
            entity_name: "Child".to_owned(),
            description: "A bounded child record.".to_owned(),
            default_classification: GraphqlSemanticClassification::Internal,
            fields: vec![
                exportable_scalar_field("id", GraphqlSemanticClassification::Internal),
                exportable_scalar_field("label", GraphqlSemanticClassification::Confidential),
            ]
            .into_boxed_slice(),
            label_fields: Vec::new(),
            record_version: None,
        };
        let parent = GraphqlEntitySemanticMetadata {
            generated_input_members: Vec::new(),
            entity_name: "Parent".to_owned(),
            description: "A reviewed parent record.".to_owned(),
            default_classification: GraphqlSemanticClassification::Internal,
            fields: vec![
                exportable_scalar_field("id", GraphqlSemanticClassification::Internal),
                exportable_scalar_field("name", GraphqlSemanticClassification::Confidential),
                GraphqlSemanticFieldMetadata {
                    field_name: "children".to_owned(),
                    description: "Bounded related child records.".to_owned(),
                    type_ref: GraphqlSemanticTypeRef::list(
                        false,
                        Some(10),
                        GraphqlSemanticTypeRef::named(
                            "Child",
                            GraphqlSemanticTypeKind::Object,
                            false,
                        ),
                    ),
                    selectable: true,
                    filter_operators: Vec::new(),
                    filter_input: None,
                    sortable: false,
                    groupable: false,
                    aggregate_operators: Vec::new(),
                    aggregate_value_kind: None,
                    relationship: Some(GraphqlSemanticRelationshipDescriptor {
                        target: "Child".to_owned(),
                        cardinality: GraphqlSemanticRelationshipCardinality::Many,
                        arguments: vec![GraphqlSemanticArgumentDescriptor {
                            graphql_name: "page".to_owned(),
                            description: "Bounded relationship page.".to_owned(),
                            type_ref: GraphqlSemanticTypeRef::named(
                                "PageInput",
                                GraphqlSemanticTypeKind::Object,
                                true,
                            ),
                        }],
                        collection_bound: Some(GraphqlSemanticCollectionBound::pageable("page")),
                    }),
                    classification: GraphqlSemanticClassification::Confidential,
                    export: GraphqlSemanticExport::Exportable,
                    has_field_policy: true,
                },
            ]
            .into_boxed_slice(),
            label_fields: Vec::new(),
            record_version: None,
        };
        let operation = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Query,
            "ReadParent",
            "Read one reviewed parent record.",
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "id".to_owned(),
                description: "Exact public parent identity.".to_owned(),
                type_ref: named_semantic_type("ID", false),
            }],
            GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .expect("relational query semantics should validate");
        let semantics = GraphqlSemanticCatalog::compose_with_custom(
            [parent, child],
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            [operation],
        )
        .expect("relational semantic catalogue should validate");
        let compiled = AiGraphqlQueryCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql")
                .expect("relational target should validate"),
            SDL,
            &semantics,
            AiGraphqlQueryCapabilityLimits::default(),
        )
        .expect("relational query capabilities should compile");
        let mut catalog = AiToolCatalog::new();
        catalog
            .register_query_capability_catalog(&compiled)
            .expect("relational query catalogue should register");
        let capability = compiled
            .capabilities()
            .next()
            .expect("relational query capability should exist");
        let definition = catalog
            .query_capability_model_definition(capability.id(), "read_parent")
            .expect("relational query definition should project");
        let plan = json!({
            "arguments": { "id": "parent-1" },
            "selections": ["id", "name", "children.id", "children.label"],
            "relationshipArguments": { "children": {} },
            "relationshipMaximumItems": { "children": 2 }
        });
        (compiled, catalog, definition, plan)
    }

    fn generated_scalar_query_definition() -> ModelToolDefinition {
        const SDL: &str = r#"
            schema { query: Query }
            type Query { Health: String! }
        "#;
        let operation = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Query,
            "Health",
            "Read bounded public health status.",
            Vec::new(),
            named_semantic_type("String", false),
            true,
        )
        .expect("scalar query semantics should validate")
        .with_result_disclosure(GraphqlSemanticResultDisclosure::new(
            GraphqlSemanticClassification::Public,
            GraphqlSemanticExport::Exportable,
        ))
        .expect("scalar result disclosure should validate");
        let semantics = GraphqlSemanticCatalog::compose_with_custom(
            [],
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            [operation],
        )
        .expect("scalar semantic catalogue should validate");
        let compiled = AiGraphqlQueryCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql")
                .expect("scalar target should validate"),
            SDL,
            &semantics,
            AiGraphqlQueryCapabilityLimits::default(),
        )
        .expect("scalar query capabilities should compile");
        let mut catalog = AiToolCatalog::new();
        catalog
            .register_query_capability_catalog(&compiled)
            .expect("scalar query catalogue should register");
        catalog
            .query_capability_model_definition(
                compiled
                    .capabilities()
                    .next()
                    .expect("scalar query capability should exist")
                    .id(),
                "health_status",
            )
            .expect("scalar query definition should project")
    }

    fn generated_automatic_mutation_definition() -> ModelToolDefinition {
        const SDL: &str = r#"
            schema { query: Query, mutation: Mutation }
            type Query { Health: String! }
            type Mutation { CreateParent(input: ParentMutationInput!): Parent! }
            type Parent { id: String!, name: String! }
            input ParentMutationInput { name: String! }
        "#;
        let parent = GraphqlEntitySemanticMetadata {
            generated_input_members: Vec::new(),
            entity_name: "Parent".to_owned(),
            description: "A reviewed parent record.".to_owned(),
            default_classification: GraphqlSemanticClassification::Internal,
            fields: vec![
                exportable_scalar_field("id", GraphqlSemanticClassification::Internal),
                exportable_scalar_field("name", GraphqlSemanticClassification::Confidential),
            ]
            .into_boxed_slice(),
            label_fields: Vec::new(),
            record_version: None,
        };
        let mutation = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Mutation,
            "CreateParent",
            "Create one reviewed parent record.",
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "input".to_owned(),
                description: "Reviewed parent mutation input.".to_owned(),
                type_ref: GraphqlSemanticTypeRef::named(
                    "ParentMutationInput",
                    GraphqlSemanticTypeKind::Object,
                    false,
                ),
            }],
            GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .expect("mutation semantics should validate")
        .with_ai_mutation_execution(AiMutationExecutionPolicy::Automatic)
        .expect("automatic mutation classification should validate");
        let semantics = GraphqlSemanticCatalog::compose_with_custom(
            [parent],
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            [mutation],
        )
        .expect("mutation semantic catalogue should validate");
        let compiled = AiGraphqlMutationCapabilityCatalog::compile_with_options(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql")
                .expect("mutation target should validate"),
            SDL,
            &semantics,
            AiGraphqlQueryCapabilityLimits::default(),
            crate::AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
                crate::AiCustomInputDisclosure::new()
                    .with_exportable_field("ParentMutationInput", "name")
                    .expect("handwritten input field should be declared"),
            ),
        )
        .expect("automatic mutation capabilities should compile");
        let mut catalog = AiToolCatalog::new();
        catalog
            .register_mutation_capability_catalog(&compiled)
            .expect("mutation catalogue should register");
        catalog
            .mutation_capability_model_definition(
                compiled
                    .capabilities()
                    .next()
                    .expect("automatic mutation should exist")
                    .id(),
                "create_parent",
            )
            .expect("mutation definition should project")
    }

    fn generated_subscription_definition() -> ModelToolDefinition {
        const SDL: &str = r#"
            schema { query: Query, subscription: Subscription }
            type Query { Health: Boolean! }
            type Subscription { ParentChanged: Parent! }
            type Parent { id: String!, name: String! }
        "#;
        let parent = GraphqlEntitySemanticMetadata {
            generated_input_members: Vec::new(),
            entity_name: "Parent".to_owned(),
            description: "A reviewed parent event.".to_owned(),
            default_classification: GraphqlSemanticClassification::Internal,
            fields: vec![
                exportable_scalar_field("id", GraphqlSemanticClassification::Internal),
                exportable_scalar_field("name", GraphqlSemanticClassification::Confidential),
            ]
            .into_boxed_slice(),
            label_fields: Vec::new(),
            record_version: None,
        };
        let subscription = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Subscription,
            "ParentChanged",
            "Observe reviewed parent changes.",
            Vec::new(),
            GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .expect("subscription semantics should validate")
        .with_subscription_observation(GraphqlSubscriptionObservationDescriptor {
            replay_mode: GraphqlSubscriptionReplayMode::ReplayThenLive,
            maximum_duration_seconds: Some(120),
            maximum_events: Some(20),
            condition_fields: vec![GraphqlSubscriptionConditionField {
                field_name: "id".to_owned(),
                operators: vec![GraphqlSubscriptionConditionOperator::Equal],
            }],
        })
        .expect("replayable subscription should validate");
        let semantics = GraphqlSemanticCatalog::compose_with_custom(
            [parent],
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            [subscription],
        )
        .expect("subscription semantic catalogue should validate");
        let compiled = AiGraphqlSubscriptionCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql")
                .expect("subscription target should validate"),
            SDL,
            &semantics,
            AiGraphqlSubscriptionCapabilityLimits::default(),
        )
        .expect("subscription capabilities should compile");
        let mut catalog = AiToolCatalog::new();
        catalog
            .register_subscription_capability_catalog(&compiled)
            .expect("subscription catalogue should register");
        catalog
            .subscription_capability_model_definition(
                compiled
                    .capabilities()
                    .next()
                    .expect("subscription capability should exist")
                    .id(),
                "parent_changed",
            )
            .expect("subscription definition should project")
    }

    fn closed_object_schema(required: Option<Value>) -> Value {
        let mut schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "optional": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }
            },
            "additionalProperties": false
        });
        if let Some(required) = required {
            schema
                .as_object_mut()
                .expect("fixture schema should be an object")
                .insert("required".to_owned(), required);
        }
        schema
    }

    fn assert_projected_objects_are_closed(schema: &Value) {
        match schema {
            Value::Object(object) => {
                if object.get("type").and_then(Value::as_str) == Some("object") {
                    assert_eq!(
                        object.get("additionalProperties"),
                        Some(&Value::Bool(false))
                    );
                    let required = object
                        .get("required")
                        .and_then(Value::as_array)
                        .expect("projected objects must emit a required array");
                    let properties = object
                        .get("properties")
                        .and_then(Value::as_object)
                        .expect("projected objects must emit properties");
                    let mut names = BTreeSet::new();
                    for value in required {
                        let name = value.as_str().expect("required names must be strings");
                        assert!(properties.contains_key(name));
                        assert!(names.insert(name));
                    }
                }
                for value in object.values() {
                    assert_projected_objects_are_closed(value);
                }
            }
            Value::Array(values) => {
                for value in values {
                    assert_projected_objects_are_closed(value);
                }
            }
            _ => {}
        }
    }

    fn start_bound_dynamic_thread(
        actor: &mut AiCodexAppServerProtocolActor,
        tools: &[ModelToolDefinition],
    ) -> String {
        actor
            .start_persistent_empty_thread(
                "model-1",
                ModelReasoningEffort::Unspecified,
                &AiCodexAppServerBootstrapInstructions::disabled(),
                tools,
            )
            .expect("generated query definition set should start a persistent empty thread");
        actor
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-generated-1"}}}"#)
            .expect("thread response should bind");
        actor
            .accept(&thread_started_notification("thread-generated-1"))
            .expect("thread notification should bind");
        "thread-generated-1".to_owned()
    }

    fn start_bound_dynamic_turn(
        actor: &mut AiCodexAppServerProtocolActor,
        thread_id: &str,
        input: &AiCodexAppServerTurnInput,
        turn_id: &str,
        request_id: u64,
    ) {
        actor
            .start_turn(thread_id, input)
            .expect("generated query turn should start");
        let response = serde_json::to_vec(&json!({
            "id": request_id,
            "result": { "turn": { "id": turn_id } }
        }))
        .expect("turn response should encode");
        actor.accept(&response).expect("turn response should bind");
        actor
            .accept(&turn_started_notification(thread_id, turn_id))
            .expect("turn notification should bind");
    }

    #[test]
    fn compact_generated_query_projects_closed_maps_and_exact_selection_paths() {
        let (_compiled, catalog, definition, plan) = generated_relational_query_surface();
        assert_eq!(
            definition
                .parameters
                .pointer("/properties/relationshipArguments/additionalProperties"),
            Some(&Value::Bool(false))
        );
        assert_eq!(
            definition
                .parameters
                .pointer("/properties/relationshipMaximumItems/additionalProperties"),
            Some(&Value::Bool(false))
        );
        assert!(
            definition
                .parameters
                .pointer("/properties/selections/items/enum")
                .and_then(Value::as_array)
                .is_some_and(|values| values.contains(&json!("children.id")))
        );
        assert!(
            definition
                .parameters
                .pointer("/properties/selections/items/oneOf")
                .is_none()
        );

        let projected = project_codex_dynamic_tools(std::slice::from_ref(&definition))
            .expect("canonical generated query schema should project");
        let schema = &projected.protocol_values[0]["inputSchema"];
        assert_eq!(
            schema.pointer("/properties/relationshipArguments/required"),
            Some(&json!([]))
        );
        assert_eq!(
            schema.pointer("/properties/relationshipArguments/additionalProperties"),
            Some(&Value::Bool(false))
        );
        assert!(
            schema
                .pointer("/properties/selections/items/enum")
                .and_then(Value::as_array)
                .is_some_and(|values| values.contains(&json!("children.id")))
        );
        assert_projected_objects_are_closed(schema);

        let scalar = generated_scalar_query_definition();
        assert!(
            scalar
                .parameters
                .pointer("/properties/selections")
                .is_none()
        );
        assert!(
            scalar
                .parameters
                .pointer("/properties/relationshipArguments")
                .is_none()
        );
        let scalar_projected = project_codex_dynamic_tools(std::slice::from_ref(&scalar))
            .expect("scalar generated query empty objects should project");
        assert!(
            scalar_projected.protocol_values[0]
                .pointer("/inputSchema/properties/selections")
                .is_none()
        );
        assert_projected_objects_are_closed(&scalar_projected.protocol_values[0]["inputSchema"]);

        let compiled = catalog
            .compile_query_capability(
                &AiToolId::parse(&definition.tool_id).expect("capability ID should parse"),
                &definition.fingerprint,
                plan,
            )
            .expect("nested generated relationship plan should compile");
        assert!(compiled.descriptor().document.contains("children"));
    }

    #[test]
    fn generated_and_mixed_definition_sets_start_persistent_empty_threads() {
        let (_, _, generated, _) = generated_relational_query_surface();
        let static_tool = dynamic_tool();
        let mut generated_only = initialized_protocol_actor();
        let _ = start_bound_dynamic_thread(&mut generated_only, std::slice::from_ref(&generated));

        let mut mixed = initialized_protocol_actor();
        let mixed_tools = [static_tool, generated];
        let create = String::from_utf8(
            mixed
                .start_persistent_empty_thread(
                    "model-1",
                    ModelReasoningEffort::Unspecified,
                    &AiCodexAppServerBootstrapInstructions::disabled(),
                    &mixed_tools,
                )
                .expect("mixed static and generated definitions should start"),
        )
        .expect("create frame should be UTF-8");
        assert!(create.contains("\"dynamicTools\""));
        assert!(create.contains("inventory_count"));
        assert!(create.contains("read_parent"));
    }

    #[test]
    fn generated_nested_plan_follows_catalog_definition_dynamic_call_and_compile_path() {
        let (_compiled, catalog, definition, plan) = generated_relational_query_surface();
        let mut actor = initialized_protocol_actor();
        let thread_id = start_bound_dynamic_thread(&mut actor, std::slice::from_ref(&definition));
        let input = AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
            ModelRequest {
                instructions: Vec::new(),
                continuation_mode: ModelContinuationMode::ProviderRetained,
                tools: vec![definition.clone()],
                ..model_request()
            },
            &AiCodexAppServerBootstrapInstructions::disabled(),
        )
        .expect("generated query retained input should validate");
        start_bound_dynamic_turn(&mut actor, &thread_id, &input, "turn-generated-1", 3);

        let started = lifecycle_notification(
            "item/started",
            json!({
                "item": {
                    "arguments": plan,
                    "id": "call-generated-1",
                    "namespace": null,
                    "status": "inProgress",
                    "tool": "read_parent",
                    "type": "dynamicToolCall"
                },
                "startedAtMs": 1,
                "threadId": thread_id,
                "turnId": "turn-generated-1"
            }),
        );
        assert!(matches!(
            actor.accept(&started),
            Ok(AiCodexAppServerInbound::DynamicToolLifecycle {
                completed: false,
                ..
            })
        ));

        let request = serde_json::to_vec(&json!({
            "id": 0,
            "method": "item/tool/call",
            "params": {
                "arguments": plan,
                "callId": "call-generated-1",
                "namespace": null,
                "threadId": thread_id,
                "tool": "read_parent",
                "turnId": "turn-generated-1"
            }
        }))
        .expect("generated query call should encode");
        let (request_id, call) = match actor
            .accept(&request)
            .expect("canonical generated nested plan should be admitted")
        {
            AiCodexAppServerInbound::DynamicToolCall {
                request_id, call, ..
            } => (request_id, call),
            other => panic!("unexpected inbound: {other:?}"),
        };
        assert_eq!(call.tool_id(), definition.tool_id);
        assert_eq!(call.tool_fingerprint(), definition.fingerprint);
        let compiled = catalog
            .compile_query_capability(
                &AiToolId::parse(call.tool_id()).expect("admitted capability ID should parse"),
                call.tool_fingerprint(),
                call.arguments().clone(),
            )
            .expect("admitted generated plan should compile");
        assert!(
            compiled
                .descriptor()
                .document
                .contains("children(page: $v1) { edges { node { id label } } }")
        );
        let result = ProviderDynamicToolResult::new(&call, json!({"ok": true}))
            .expect("compiled generated result should validate");
        actor
            .dynamic_tool_response(request_id, &result)
            .expect("exact generated responder path should encode");
    }

    #[test]
    fn generated_query_retained_create_and_resume_keep_the_frozen_definition_set() {
        let (_, _, definition, _) = generated_relational_query_surface();
        let input = AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
            ModelRequest {
                instructions: Vec::new(),
                continuation_mode: ModelContinuationMode::ProviderRetained,
                tools: vec![definition.clone()],
                ..model_request()
            },
            &AiCodexAppServerBootstrapInstructions::disabled(),
        )
        .expect("frozen generated input should validate");
        let mut actor = initialized_protocol_actor();
        let thread_id = start_bound_dynamic_thread(&mut actor, input.tools());
        start_bound_dynamic_turn(&mut actor, &thread_id, &input, "turn-generated-1", 3);
        actor
            .accept(&turn_completed_notification(&thread_id, "turn-generated-1"))
            .expect("first generated turn should complete");

        let cursor = crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", &thread_id)
            .expect("generated cursor should validate");
        actor
            .resume_thread(&cursor, &input)
            .expect("unchanged frozen generated definitions should resume");
        actor
            .accept(br#"{"id":4,"result":{"thread":{"id":"thread-generated-1"}}}"#)
            .expect("resume response should bind");
        actor
            .accept(&thread_started_notification(&thread_id))
            .expect("resume notification should bind");
        start_bound_dynamic_turn(&mut actor, &thread_id, &input, "turn-generated-2", 5);

        let mut changed = definition;
        changed.description = "Changed after binding.".to_owned();
        let changed_input = AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
            ModelRequest {
                instructions: Vec::new(),
                continuation_mode: ModelContinuationMode::ProviderRetained,
                tools: vec![changed],
                ..model_request()
            },
            &AiCodexAppServerBootstrapInstructions::disabled(),
        )
        .expect("changed generated definition remains structurally valid");
        actor
            .accept(&turn_completed_notification(&thread_id, "turn-generated-2"))
            .expect("second generated turn should complete");
        assert!(matches!(
            actor.resume_thread(&cursor, &changed_input),
            Err(ProviderError::Rejected)
        ));
        actor
            .resume_thread(&cursor, &input)
            .expect("exact frozen generated definitions should remain resumable");
    }

    #[test]
    fn codex_projection_rejects_malformed_required_and_unrepresentable_generated_shapes() {
        let (_compiled, catalog, definition, plan) = generated_relational_query_surface();
        let catalog_id = AiToolId::parse(&definition.tool_id).expect("capability ID should parse");
        assert!(matches!(
            catalog.compile_query_capability(&catalog_id, "stale-fingerprint", plan.clone()),
            Err(crate::AiError::Forbidden)
        ));

        let mutation = generated_automatic_mutation_definition();
        let mutation_id = AiToolId::parse(&mutation.tool_id).expect("mutation ID should parse");
        assert!(matches!(
            catalog.query_capability_model_definition(&mutation_id, "create_parent"),
            Err(crate::AiError::Forbidden)
        ));
        assert!(matches!(
            catalog.compile_query_capability(&mutation_id, &mutation.fingerprint, plan),
            Err(crate::AiError::Forbidden)
        ));

        let subscription = generated_subscription_definition();
        assert!(
            serde_json::to_string(&subscription.parameters)
                .expect("subscription schema should encode")
                .contains("oneOf")
        );
        assert!(matches!(
            project_codex_dynamic_tools(std::slice::from_ref(&subscription)),
            Err(ProviderError::Rejected)
        ));

        for required in [
            json!("fields"),
            json!({"fields": true}),
            json!([1]),
            json!(["fields", "fields"]),
            json!(["unknown"]),
        ] {
            let mut malformed = definition.clone();
            malformed.parameters = closed_object_schema(Some(required));
            malformed
                .parameters
                .as_object_mut()
                .expect("schema")
                .insert(
                    "properties".to_owned(),
                    json!({
                        "fields": {
                            "type": "object",
                            "properties": {},
                            "additionalProperties": false
                        }
                    }),
                );
            assert!(
                matches!(
                    project_codex_dynamic_tools(std::slice::from_ref(&malformed)),
                    Err(ProviderError::Rejected)
                ),
                "malformed required must remain rejected"
            );
        }

        let mut unknown_keyword = definition.clone();
        unknown_keyword.parameters = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "fields": { "$ref": "#/definitions/fields" }
            },
            "required": ["fields"],
            "additionalProperties": false
        });
        assert!(matches!(
            project_codex_dynamic_tools(std::slice::from_ref(&unknown_keyword)),
            Err(ProviderError::Rejected)
        ));

        let mut unbounded = definition.clone();
        unbounded.parameters = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "fields": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": true
                }
            },
            "required": [],
            "additionalProperties": false
        });
        assert!(matches!(
            project_codex_dynamic_tools(std::slice::from_ref(&unbounded)),
            Err(ProviderError::Rejected)
        ));

        let omitted = ModelToolDefinition {
            tool_id: "closed.optional".to_owned(),
            provider_name: "closed_optional".to_owned(),
            fingerprint: "b".repeat(64),
            description: "Closed optional object.".to_owned(),
            parameters: closed_object_schema(None),
            strict: true,
            defer_loading: false,
        };
        let explicit_empty = ModelToolDefinition {
            parameters: closed_object_schema(Some(json!([]))),
            ..omitted.clone()
        };
        let omitted_projection = project_codex_dynamic_tools(std::slice::from_ref(&omitted))
            .expect("omitted required is the empty set");
        let explicit_projection =
            project_codex_dynamic_tools(std::slice::from_ref(&explicit_empty))
                .expect("explicit empty required remains admitted");
        assert_eq!(
            omitted_projection.protocol_values[0]["inputSchema"],
            explicit_projection.protocol_values[0]["inputSchema"]
        );
        assert_eq!(
            omitted_projection.protocol_values[0].pointer("/inputSchema/required"),
            Some(&json!([]))
        );
        assert_eq!(
            omitted_projection.protocol_values[0]
                .pointer("/inputSchema/properties/optional/required"),
            Some(&json!([]))
        );
        assert_ne!(
            omitted_projection.fingerprints,
            explicit_projection.fingerprints
        );
    }

    #[test]
    fn dynamic_tools_only_profile_requires_direct_model_and_closes_native_surfaces() {
        for mode in [
            AiCodexAppServerModelToolMode::CodeMode,
            AiCodexAppServerModelToolMode::CodeModeOnly,
        ] {
            assert!(matches!(
                AiCodexAppServerLaunchProfile::experimental_dynamic_tools_only_v1(mode),
                Err(ProviderError::InvalidConfiguration(_))
            ));
        }
        let profile = AiCodexAppServerLaunchProfile::experimental_dynamic_tools_only_v1(
            AiCodexAppServerModelToolMode::Direct,
        )
        .expect("direct-tool profile should validate");
        assert!(profile.supports_experimental_dynamic_tools());
        assert!(profile.requires_isolated_configuration_home());
        let arguments = profile.codex_arguments();
        assert_eq!(
            &arguments[..3],
            ["app-server", "--stdio", "--strict-config"]
        );
        assert!(!arguments.contains(&"--enable"));
        for feature in DYNAMIC_TOOLS_ONLY_DISABLED_FEATURES {
            if *feature == CODE_MODE_HOST_FEATURE {
                assert!(
                    !arguments
                        .windows(2)
                        .any(|pair| pair == ["--disable", *feature]),
                    "Codex 0.148.0 requires the process-level {feature} gate for direct dynamicToolCall delivery"
                );
                continue;
            }
            assert!(
                arguments
                    .windows(2)
                    .any(|pair| pair == ["--disable", *feature]),
                "missing disabled feature {feature}"
            );
        }

        let web_profile = profile.with_web_search(true);
        let web_arguments = web_profile.codex_arguments();
        assert!(web_profile.web_search_enabled());
        assert!(
            !web_arguments
                .windows(2)
                .any(|pair| pair == ["--disable", "standalone_web_search"])
        );
        for feature in DYNAMIC_TOOLS_ONLY_DISABLED_FEATURES {
            if matches!(*feature, CODE_MODE_HOST_FEATURE | "standalone_web_search") {
                continue;
            }
            assert!(
                web_arguments
                    .windows(2)
                    .any(|pair| pair == ["--disable", *feature]),
                "web search must not widen native feature {feature}"
            );
        }
    }

    #[test]
    fn provider_advertises_only_implemented_retained_local_capabilities() {
        let counters = Arc::new(Counters::new());
        let provider = AiCodexAppServerProvider::new(registration("1.0.0"), pool(counters, 1, 2));
        let capabilities = provider.capabilities();
        assert!(capabilities.streaming);
        assert!(capabilities.local);
        assert!(capabilities.provider_retained_continuation);
        assert!(!capabilities.custom_tools);
        assert!(!capabilities.stateless_continuation);
        assert!(!capabilities.web_search);
        assert!(!capabilities.code_execution);

        let web_provider = AiCodexAppServerProvider::new(
            web_search_registration("1.0.0"),
            pool(Arc::new(Counters::new()), 1, 2),
        );
        assert!(web_provider.capabilities().web_search);

        let dynamic_provider = AiCodexAppServerProvider::new(
            dynamic_registration("1.0.0"),
            pool(Arc::new(Counters::new()), 1, 2),
        );
        assert!(dynamic_provider.capabilities().custom_tools);
        assert!(
            dynamic_provider
                .capabilities()
                .provider_retained_continuation
        );

        let unverified_dynamic_provider = AiCodexAppServerProvider::new(
            dynamic_registration("1.0.0"),
            AiCodexAppServerRunPool::new(
                Arc::new(TextOnlyFactory),
                AiCodexAppServerRunLimits::default(),
            ),
        );
        assert!(!unverified_dynamic_provider.capabilities().custom_tools);
    }

    pub(super) fn turn() -> AiCodexAppServerTurnInput {
        AiCodexAppServerTurnInput::new(
            "model-1",
            vec!["trusted".to_owned()],
            vec!["hello".to_owned()],
            ModelReasoningEffort::Unspecified,
            128,
        )
        .expect("test turn should validate")
    }

    fn turn_with_effort(effort: ModelReasoningEffort) -> AiCodexAppServerTurnInput {
        let mut input = turn();
        input.reasoning_effort = effort;
        input
    }

    pub(super) fn model_request() -> ModelRequest {
        ModelRequest {
            model: "model-1".to_owned(),
            instructions: vec!["trusted".to_owned()],
            input: vec![ModelInputBlock::Text {
                text: "hello".to_owned(),
            }],
            continuation: None,
            continuation_mode: ModelContinuationMode::StatelessReplay,
            tools: Vec::new(),
            builtin_tools: Vec::new(),
            maximum_builtin_tool_calls: None,
            reasoning_summary: ModelReasoningSummaryRequest::Disabled,
            reasoning_effort: ModelReasoningEffort::Unspecified,
            output_schema: None,
            maximum_output_tokens: Some(128),
        }
    }

    fn dynamic_model_request() -> ModelRequest {
        ModelRequest {
            instructions: Vec::new(),
            continuation_mode: ModelContinuationMode::ProviderRetained,
            tools: vec![dynamic_tool()],
            ..model_request()
        }
    }

    #[test]
    fn native_approved_outcome_continues_as_new_json_input_without_duplicate_callback() {
        let value = json!({"formatVersion":1,"kind":"FrameworkApprovedToolOutcome","toolCallId":uuid::Uuid::new_v4(),"providerCallId":"consumed-call","toolId":"records.update","state":"completed","output":{"changed":true}});
        let mut request = dynamic_model_request();
        request.continuation = Some(crate::ModelContinuation::ProviderResponse {
            response_id: "settled-turn".to_owned(),
        });
        request.input = vec![ModelInputBlock::Json {
            value: value.clone(),
        }];
        let input = AiCodexAppServerTurnInput::try_from_dynamic_request(request.clone()).unwrap();
        assert_eq!(input.input(), &[value.to_string()]);
        request.input = vec![ModelInputBlock::ToolResult {
            call_id: "consumed-call".to_owned(),
            tool_id: "records.update".to_owned(),
            output: json!({"changed":true}),
        }];
        assert!(AiCodexAppServerTurnInput::try_from_dynamic_request(request.clone()).is_err());
        request.input = vec![ModelInputBlock::Json {
            value: json!({"kind":"FrameworkApprovedToolOutcome","output":{"changed":true}}),
        }];
        assert!(AiCodexAppServerTurnInput::try_from_dynamic_request(request).is_err());
    }

    fn web_search_model_request(
        domains: ModelWebSearchDomainPolicy,
        maximum_calls: u64,
    ) -> ModelRequest {
        ModelRequest {
            builtin_tools: vec![ModelBuiltinTool::WebSearch { domains }],
            maximum_builtin_tool_calls: Some(maximum_calls),
            ..model_request()
        }
    }

    fn web_search_turn(
        domains: ModelWebSearchDomainPolicy,
        maximum_calls: u64,
    ) -> AiCodexAppServerTurnInput {
        AiCodexAppServerTurnInput::try_from_model_request(web_search_model_request(
            domains,
            maximum_calls,
        ))
        .expect("web-search request should convert")
    }

    fn initialized_protocol_actor() -> AiCodexAppServerProtocolActor {
        let mut actor =
            AiCodexAppServerProtocolActor::new(64 * 1024).expect("test guard should validate");
        actor
            .initialize("test_client", "Test Client", "0.147.0")
            .expect("initialize should encode");
        assert!(matches!(
            actor.accept(br#"{"id":1,"result":{"userAgent":"test"}}"#),
            Ok(AiCodexAppServerInbound::Response {
                method: "initialize",
                ..
            })
        ));
        actor
            .initialized()
            .expect("initialized notification should encode");
        actor
    }

    fn remote_control_status(status: &str) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "method": REMOTE_CONTROL_STATUS_CHANGED,
            "params": {
                "status": status,
                "serverName": "development",
                "installationId": "84b5c758-086b-41ec-832e-3cfb72779186",
                "environmentId": null,
            },
            "emittedAtMs": 1_786_484_733_704_u64,
        }))
        .expect("status notification should encode")
    }

    fn lifecycle_notification(method: &str, params: Value) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "emittedAtMs": 1_786_484_733_705_i64,
            "method": method,
            "params": params,
        }))
        .expect("lifecycle notification should encode")
    }

    fn lifecycle_notification_without_timestamp(method: &str, params: Value) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "method": method,
            "params": params,
        }))
        .expect("timestamp-free lifecycle notification should encode")
    }

    fn runtime_warning_notification(thread_id: Option<&str>, message: &str) -> Vec<u8> {
        let params = thread_id.map_or_else(
            || json!({"message": message}),
            |thread_id| json!({"threadId": thread_id, "message": message}),
        );
        lifecycle_notification(RUNTIME_WARNING, params)
    }

    fn runtime_warning_without_timestamp(thread_id: Option<&str>, message: &str) -> Vec<u8> {
        let params = thread_id.map_or_else(
            || json!({"message": message}),
            |thread_id| json!({"threadId": thread_id, "message": message}),
        );
        lifecycle_notification_without_timestamp(RUNTIME_WARNING, params)
    }

    fn reasoning_lifecycle_notification(
        method: &str,
        item_id: &str,
        content: Value,
        summary: Value,
    ) -> Vec<u8> {
        let timestamp_key = if method == "item/started" {
            "startedAtMs"
        } else {
            "completedAtMs"
        };
        let mut params = json!({
            "threadId": "thread-1",
            "turnId": "turn-1",
            "item": {
                "id": item_id,
                "type": "reasoning",
                "content": content,
                "summary": summary,
            },
        });
        params
            .as_object_mut()
            .expect("reasoning params should be an object")
            .insert(timestamp_key.to_owned(), json!(1));
        lifecycle_notification(method, params)
    }

    fn thread_started_notification(thread_id: &str) -> Vec<u8> {
        lifecycle_notification("thread/started", json!({"thread": {"id": thread_id}}))
    }

    fn thread_status_notification(thread_id: &str, status: Value) -> Vec<u8> {
        lifecycle_notification(
            "thread/status/changed",
            json!({"threadId": thread_id, "status": status}),
        )
    }

    fn turn_started_notification(thread_id: &str, turn_id: &str) -> Vec<u8> {
        lifecycle_notification(
            "turn/started",
            json!({
                "threadId": thread_id,
                "turn": {"id": turn_id, "items": [], "status": "inProgress"},
            }),
        )
    }

    fn turn_completed_notification(thread_id: &str, turn_id: &str) -> Vec<u8> {
        lifecycle_notification(
            "turn/completed",
            json!({
                "threadId": thread_id,
                "turn": {"id": turn_id, "items": [], "status": "completed"},
            }),
        )
    }

    fn token_usage_notification(thread_id: &str, turn_id: &str) -> Vec<u8> {
        lifecycle_notification(
            THREAD_TOKEN_USAGE_UPDATED,
            json!({
                "threadId": thread_id,
                "turnId": turn_id,
                "tokenUsage": {
                    "last": {
                        "cacheWriteInputTokens": 0,
                        "cachedInputTokens": 0,
                        "inputTokens": 1,
                        "outputTokens": 1,
                        "reasoningOutputTokens": 0,
                        "totalTokens": 2,
                    },
                    "total": {
                        "cacheWriteInputTokens": 0,
                        "cachedInputTokens": 0,
                        "inputTokens": 1,
                        "outputTokens": 1,
                        "reasoningOutputTokens": 0,
                        "totalTokens": 2,
                    },
                    "modelContextWindow": 128000,
                },
            }),
        )
    }

    #[test]
    fn ignored_read_state_positive_baseline() {
        let frame = lifecycle_notification(
            "thread/readState/changed",
            json!({
                "threadId": "thread-1", "readState": {"revision": "r1", "firstUnread": null}
            }),
        );
        let mut strict = active_protocol_actor();
        assert!(strict.accept(&frame).is_err());
        let mut tolerant = active_protocol_actor().with_ignored_read_state_notifications();
        assert!(tolerant.accept(&frame).is_ok());
        tolerant
            .accept(&token_usage_notification("thread-1", "turn-1"))
            .unwrap();
        tolerant
            .accept(&turn_completed_notification("thread-1", "turn-1"))
            .unwrap();
    }

    fn read_marker(params: Value) -> Vec<u8> {
        lifecycle_notification("thread/readState/changed", params)
    }

    fn valid_read_marker() -> Value {
        json!({"threadId":"thread-1", "readState":{"revision":"r1", "firstUnread":null}})
    }

    #[test]
    fn ignored_read_state_preserves_all_protocol_state_and_between_turns() {
        let mut actor = active_protocol_actor().with_ignored_read_state_notifications();
        for position in [
            Value::Null,
            json!({"type":"threadStart"}),
            json!({"type":"turn","turnId":"previous-turn"}),
        ] {
            let before = format!("{actor:?}");
            let mut params = valid_read_marker();
            params["readState"]["firstUnread"] = position;
            assert_eq!(
                actor.accept(&read_marker(params)).unwrap(),
                AiCodexAppServerInbound::IgnoredNotification
            );
            let mut expected = before;
            let count = actor.ignored_notification_count();
            expected = expected.replace(
                &format!("ignored_notification_count: {}", count - 1),
                &format!("ignored_notification_count: {count}"),
            );
            assert_eq!(format!("{actor:?}"), expected);
        }
        actor
            .accept(&token_usage_notification("thread-1", "turn-1"))
            .unwrap();
        actor
            .accept(&turn_completed_notification("thread-1", "turn-1"))
            .unwrap();
        assert!(actor.active_turn_id.is_none());
        assert_eq!(
            actor.accept(&read_marker(valid_read_marker())).unwrap(),
            AiCodexAppServerInbound::IgnoredNotification
        );
        assert!(actor.active_turn_id.is_none());
    }

    #[test]
    fn ignored_read_state_flood_is_lifetime_bounded() {
        let mut actor = active_protocol_actor().with_ignored_read_state_notifications();
        let frame = read_marker(valid_read_marker());
        for _ in 0..32 {
            assert_eq!(
                actor.accept(&frame).unwrap(),
                AiCodexAppServerInbound::IgnoredNotification
            );
        }
        for _ in 0..1000 {
            assert!(actor.accept(&frame).is_err());
        }
        assert_eq!(actor.ignored_notification_count(), 32);
        actor
            .accept(&token_usage_notification("thread-1", "turn-1"))
            .unwrap();
        actor
            .accept(&turn_completed_notification("thread-1", "turn-1"))
            .unwrap();
        assert!(actor.accept(&frame).is_err());
    }

    #[test]
    fn ignored_read_state_refuses_unproven_payloads_and_methods() {
        let mut actor = active_protocol_actor().with_ignored_read_state_notifications();
        for params in [
            json!({}),
            json!({"threadId":"other", "readState":{"revision":"r1"}}),
            json!({"threadId":"thread-1", "readState":{"revision":""}}),
            json!({"threadId":"thread-1", "readState":{"revision":1}}),
            json!({"threadId":"thread-1", "readState":{"revision":"r1","effectExecuted":true}}),
            json!({"threadId":"thread-1", "readState":{"revision":"r1","firstUnread":{"type":"toolCall"}}}),
            json!({"threadId":"thread-1", "readState":{"revision":"r1","firstUnread":{"type":"turn","turnId":"x","usage":1}}}),
            json!({"threadId":"thread-1", "readState":{"revision":"r1"},"approval":true}),
            json!({"threadId":"thread-1", "readState":{"revision":"r1"},"tokenUsage":{}}),
            json!({"threadId":"thread-1", "readState":{"revision":"r1"},"turn":{"status":"completed"}}),
        ] {
            assert!(actor.accept(&read_marker(params)).is_err());
        }
        for method in [
            "item/futureTool",
            "turn/futureOutcome",
            "thread/tokenUsage/future",
            "approval/future",
            "account/rateLimits/updated",
            "turn/moderationMetadata",
            "thread/readState/future",
            "thread/readState/changed\nforged",
            &"x".repeat(10000),
        ] {
            assert!(
                actor
                    .accept(&lifecycle_notification(method, valid_read_marker()))
                    .is_err()
            );
        }
        for frame in [
            json!({"id":99,"method":"thread/readState/changed","params":valid_read_marker()}),
            json!({"method":"thread/readState/changed","params":valid_read_marker(),"extra":true}),
            json!({"method":"thread/readState/changed","params":null}),
        ] {
            assert!(actor.accept(&serde_json::to_vec(&frame).unwrap()).is_err());
        }
        assert!(actor.accept(b"{").is_err());
        for frame in [
            br#"{"method":"thread/readState/changed","params":{"threadId":"thread-1","readState":{"revision":"r1","firstUnread":{"type":"threadStart","effectExecuted":true}}}}"#.as_slice(),
            br#"{"method":"thread/readState/changed","params":{"threadId":"other","threadId":"thread-1","readState":{"revision":"r1"}}}"#.as_slice(),
            br#"{"method":"thread/readState/changed","params":{"threadId":"thread-1","readState":{"revision":"r1","revision":"r2"}}}"#.as_slice(),
            br#"{"method":"thread/readState/changed","emittedAtMs":0,"params":{"threadId":"thread-1","readState":{"revision":"r1"}}}"#.as_slice(),
        ] { assert!(actor.accept(frame).is_err()); }
        let unknown_item = lifecycle_notification(
            "item/started",
            json!({"threadId":"thread-1","turnId":"turn-1","item":{"id":"unknown-item","type":"futureTool"}}),
        );
        assert!(actor.accept(&unknown_item).is_err());
        let frame = read_marker(valid_read_marker());
        let mut padded = vec![b' '; 8 * 1024];
        padded.extend_from_slice(&frame);
        assert!(actor.accept(&padded).is_err());
        actor.maximum_frame_bytes = frame.len() - 1;
        assert!(actor.accept(&frame).is_err());
        assert_eq!(actor.ignored_notification_count(), 0);
    }

    #[test]
    fn ignored_read_state_cannot_replace_outstanding_effect_or_outcome() {
        let mut actor = active_protocol_actor().with_ignored_read_state_notifications();
        actor
            .started_dynamic_calls
            .insert("call-1".into(), "tool-1".into());
        actor.accept(&read_marker(valid_read_marker())).unwrap();
        assert_eq!(actor.started_dynamic_calls.len(), 1);
        assert!(
            actor
                .accept(&turn_completed_notification("thread-1", "turn-1"))
                .is_err()
        );
        assert!(matches!(
            codex_dispatch_outcome(Err(ProviderError::Rejected)),
            AiProviderDispatchOutcome::FailedAfterPossibleDispatch(_)
        ));
    }

    #[test]
    fn ignored_read_state_cleanup_initialization_and_absence_stay_strict() {
        for mut actor in [
            AiCodexAppServerProtocolActor::new(65536).unwrap(),
            initialized_protocol_actor(),
            deleting_protocol_actor(),
        ] {
            actor = actor.with_ignored_read_state_notifications();
            assert!(actor.accept(&read_marker(valid_read_marker())).is_err());
            assert_eq!(actor.ignored_notification_count(), 0);
        }
        let mut actor = active_protocol_actor().with_ignored_read_state_notifications();
        // Even a bound actor cannot ignore during an absence scan.
        actor.thread_absence_scan = Some(ThreadAbsenceScanState {
            target_fingerprint: "target".into(),
            archived: false,
            next_cursor: None,
            seen_cursor_fingerprints: BTreeSet::new(),
            pages: 0,
            records: 0,
            awaiting_response: true,
        });
        assert!(actor.accept(&read_marker(valid_read_marker())).is_err());
    }

    #[test]
    fn ignored_read_state_initialize_bytes_are_identical() {
        // Independent pre-policy byte fixtures, including trailing newlines.
        // Dependency feature unification may enable serde_json/preserve_order;
        // both map orderings existed before this policy. Do not derive these
        // fixtures from the production opt-out list or encoder.
        let insertion_baseline = concat!(
            r#"{"id":1,"method":"initialize","params":{"clientInfo":{"name":"client","title":"Client","version":"1.0.0"},"capabilities":{"optOutNotificationMethods":["#,
            r#""thread/status/changed","thread/readState/changed","thread/settings/updated","thread/goal/cleared","mcpServer/startupStatus/updated","account/rateLimits/updated","account/updated","turn/moderationMetadata"]}}}"#,
            "\n",
        );
        let sorted_baseline = concat!(
            r#"{"id":1,"method":"initialize","params":{"capabilities":{"optOutNotificationMethods":["#,
            r#""thread/status/changed","thread/readState/changed","thread/settings/updated","thread/goal/cleared","mcpServer/startupStatus/updated","account/rateLimits/updated","account/updated","turn/moderationMetadata"]},"#,
            r#""clientInfo":{"name":"client","title":"Client","version":"1.0.0"}}}"#,
            "\n",
        );
        let map_order_probe = json!({"z": 0, "a": 0});
        let insertion_order = map_order_probe.as_object().unwrap().keys().next().unwrap() == "z";
        for dynamic in [false, true] {
            let mut strict = AiCodexAppServerProtocolActor::new(65536).unwrap();
            let mut opted = AiCodexAppServerProtocolActor::new(65536)
                .unwrap()
                .with_ignored_read_state_notifications();
            let a = if dynamic {
                strict.initialize_with_dynamic_tools("client", "Client", "1.0.0")
            } else {
                strict.initialize("client", "Client", "1.0.0")
            }
            .unwrap();
            let b = if dynamic {
                opted.initialize_with_dynamic_tools("client", "Client", "1.0.0")
            } else {
                opted.initialize("client", "Client", "1.0.0")
            }
            .unwrap();
            let expected = match (insertion_order, dynamic) {
                (true, false) => insertion_baseline.to_owned(),
                (false, false) => sorted_baseline.to_owned(),
                (true, true) => {
                    insertion_baseline.replacen("]}}}", r#"],"experimentalApi":true}}}"#, 1)
                }
                (false, true) => sorted_baseline.replacen(
                    r#""capabilities":{"#,
                    r#""capabilities":{"experimentalApi":true,"#,
                    1,
                ),
            };
            assert_eq!(a, expected.as_bytes());
            assert_eq!(a, b);
        }
    }
    #[tokio::test]
    async fn ignored_read_state_cannot_extend_deadline_or_report_clean_completion() {
        let counters = Arc::new(Counters::new());
        let pool = pool(counters.clone(), 1, 2);
        let binding = binding();
        let entry = pool.entry(binding, registration("1.0.0")).await.unwrap();
        entry.turn_active.store(true, Ordering::Release);
        let mut actor = active_protocol_actor().with_ignored_read_state_notifications();
        let source: ProviderEventStream = Box::pin(async_stream::try_stream! {
            for _ in 0..32 {
                let inbound = actor.accept(&read_marker(valid_read_marker()))?;
                assert_eq!(inbound, AiCodexAppServerInbound::IgnoredNotification);
                tokio::task::yield_now().await;
            }
            std::future::pending::<()>().await;
            yield ProviderEvent::ResponseCompleted { response_id: None };
        });
        let mut guarded = pool
            .guard_turn_stream(
                binding,
                entry,
                tokio::time::Instant::now() + Duration::from_millis(20),
                source,
            )
            .unwrap();
        let outcome = tokio::time::timeout(Duration::from_secs(1), guarded.next())
            .await
            .unwrap();
        assert!(matches!(
            outcome,
            Some(Err(ProviderError::Classified(
                AiProviderFailureCategory::Timeout
            )))
        ));
        assert!(pool.inner.entries.lock().await.is_empty());
        assert_eq!(counters.shutdowns.load(Ordering::SeqCst), 1);
    }

    fn active_protocol_actor() -> AiCodexAppServerProtocolActor {
        let mut actor = initialized_protocol_actor();
        actor
            .start_fresh_thread(&turn())
            .expect("thread start should encode");
        actor
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
            .expect("thread response should bind");
        actor
            .accept(&thread_started_notification("thread-1"))
            .expect("thread notification should bind");
        actor
            .start_turn("thread-1", &turn())
            .expect("turn start should encode");
        actor
            .accept(br#"{"id":3,"result":{"turn":{"id":"turn-1"}}}"#)
            .expect("turn response should bind");
        actor
            .accept(&turn_started_notification("thread-1", "turn-1"))
            .expect("turn notification should bind");
        actor
    }

    fn active_web_search_protocol_actor(
        domains: ModelWebSearchDomainPolicy,
        maximum_calls: u64,
    ) -> AiCodexAppServerProtocolActor {
        let input = web_search_turn(domains, maximum_calls);
        let mut actor = initialized_protocol_actor();
        actor
            .start_fresh_thread(&input)
            .expect("web-search thread start should encode");
        actor
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
            .expect("thread response should bind");
        actor
            .accept(&thread_started_notification("thread-1"))
            .expect("thread notification should bind");
        actor
            .start_turn("thread-1", &input)
            .expect("web-search turn start should encode");
        actor
            .accept(br#"{"id":3,"result":{"turn":{"id":"turn-1"}}}"#)
            .expect("turn response should bind");
        actor
            .accept(&turn_started_notification("thread-1", "turn-1"))
            .expect("turn notification should bind");
        actor
    }

    fn deleting_protocol_actor() -> AiCodexAppServerProtocolActor {
        let mut actor = initialized_protocol_actor();
        actor
            .start_fresh_thread(&turn())
            .expect("thread start should encode");
        actor
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
            .expect("thread response should bind");
        actor
            .accept(&thread_started_notification("thread-1"))
            .expect("thread notification should bind");
        let cursor = crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-1")
            .expect("cursor should validate");
        actor.delete_thread(&cursor).expect("delete should encode");
        actor
    }

    fn provider_context(profile_id: &str, request: &ModelRequest) -> ProviderRequestContext {
        let session_id = AiSessionId::new();
        let run_id = AiRunId::new();
        let attempt_id = Uuid::new_v4();
        let manifest = crate::AiEgressManifest {
            provider_profile_id: profile_id.to_owned(),
            provider_kind: ProviderKind::LocalHarness.as_str().to_owned(),
            model: request.model.clone(),
            destination: "local-codex".to_owned(),
            destination_trust: crate::AiDestinationTrust::Local,
            capability: crate::AiEgressCapability::ModelInference,
            scope: crate::AiScope::new("project", "test"),
            session_id: Some(session_id),
            run_id: Some(run_id),
            sources: vec![crate::AiDataSourceRef {
                kind: "message".to_owned(),
                reference: "synthetic".to_owned(),
                classification: crate::DataClassification::Public,
                trust: crate::AiSourceTrust::UserProvided,
            }],
            estimated_bytes: request.conservative_egress_bytes(),
            estimated_tokens: 100,
            attachment_count: 0,
            purpose: "test".to_owned(),
            retention: "none".to_owned(),
            residency: None,
            policy_version: "test".to_owned(),
            consent_reference: None,
        };
        let proof = crate::AiEgressDecision::allow(&manifest, "test", "test-user")
            .authorize(&manifest)
            .expect("manifest should authorize");
        let budget = crate::AiBudgetReservation::new_reserved_with_reasoning_effort(
            crate::AiBudgetReservationId::new(),
            run_id,
            attempt_id,
            1,
            ProviderKind::LocalHarness,
            &request.model,
            request.reasoning_effort,
            "test-pricing-v1",
            crate::AiBudgetAmounts {
                input_tokens: 1_000,
                output_tokens: 1_000,
                runs: 1,
                ..crate::AiBudgetAmounts::default()
            },
            time::OffsetDateTime::now_utc() + time::Duration::hours(1),
        )
        .expect("budget should validate")
        .authorize_provider_call_with_reasoning_effort(
            run_id,
            attempt_id,
            1,
            &ProviderKind::LocalHarness,
            &request.model,
            request.reasoning_effort,
            request.maximum_output_tokens.unwrap_or_default(),
            0,
            time::OffsetDateTime::now_utc(),
        )
        .expect("budget should authorize");
        ProviderRequestContext::new(session_id, run_id, "test", budget, manifest, proof)
            .expect("context should validate")
            .with_run_binding(
                AiProviderRunBinding::new_for_principal_reference(
                    session_id,
                    run_id,
                    attempt_id,
                    1,
                    &principal_reference(),
                )
                .expect("binding should validate"),
            )
            .expect("binding should match context")
    }

    fn pool(
        counters: Arc<Counters>,
        maximum_processes: usize,
        maximum_turns: u32,
    ) -> AiCodexAppServerRunPool {
        let limits = AiCodexAppServerRunLimits::new(
            maximum_processes,
            maximum_turns,
            Duration::from_secs(1),
            Duration::from_secs(1),
            Duration::from_secs(1),
            Duration::from_secs(1),
        )
        .expect("test limits should validate");
        AiCodexAppServerRunPool::new(Arc::new(FakeFactory { counters }), limits)
    }

    #[tokio::test]
    async fn one_exact_binding_reuses_one_process_across_fresh_turns() {
        let counters = Arc::new(Counters::new());
        let pool = pool(counters.clone(), 2, 4);
        let binding = binding();
        for _ in 0..2 {
            let events = pool
                .start_fresh_turn(binding, registration("1.0.0"), turn())
                .await
                .expect("turn should start")
                .collect::<Vec<_>>()
                .await;
            assert_eq!(events.len(), 4);
        }
        assert_eq!(counters.launches.load(Ordering::SeqCst), 1);
        assert_eq!(counters.turns.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn detached_cleanup_uses_a_fresh_process_for_fail_closed_absence_confirmation() {
        let cursor = crate::AiProviderSessionCursor::new(
            "codex.app_server.thread.v2",
            "thread-retained-test",
        )
        .expect("retained cursor should validate");
        let counters = Arc::new(Counters::new());
        counters.delete_fails.store(true, Ordering::SeqCst);
        let deletion_pool = pool(counters.clone(), 2, 4);

        deletion_pool
            .delete_or_confirm_detached_thread_absent(registration("1.0.0"), &cursor)
            .await
            .expect("authoritative absence should complete cleanup");
        assert_eq!(counters.launches.load(Ordering::SeqCst), 2);
        assert_eq!(counters.deleted_threads.load(Ordering::SeqCst), 1);
        assert_eq!(counters.absence_confirmations.load(Ordering::SeqCst), 1);

        let present_counters = Arc::new(Counters::new());
        present_counters.delete_fails.store(true, Ordering::SeqCst);
        present_counters
            .absence_confirmed
            .store(false, Ordering::SeqCst);
        let present_pool = pool(present_counters.clone(), 2, 4);
        assert!(matches!(
            present_pool
                .delete_or_confirm_detached_thread_absent(registration("1.0.0"), &cursor)
                .await,
            Err(ProviderError::Rejected)
        ));
        assert_eq!(present_counters.launches.load(Ordering::SeqCst), 2);
        assert_eq!(
            present_counters
                .absence_confirmations
                .load(Ordering::SeqCst),
            1
        );
    }

    #[tokio::test]
    async fn detached_cleanup_requires_absence_even_after_delete_acknowledgement() {
        let cursor = crate::AiProviderSessionCursor::new(
            "codex.app_server.thread.v2",
            "thread-retained-test",
        )
        .unwrap();
        let counters = Arc::new(Counters::new());
        counters.absence_confirmed.store(false, Ordering::SeqCst);
        let deletion_pool = pool(counters.clone(), 2, 4);
        assert!(
            deletion_pool
                .delete_or_confirm_detached_thread_absent(registration("1.0.0"), &cursor,)
                .await
                .is_err()
        );
        assert_eq!(counters.deleted_threads.load(Ordering::SeqCst), 1);
        assert_eq!(counters.absence_confirmations.load(Ordering::SeqCst), 1);
        assert_eq!(counters.shutdowns.load(Ordering::SeqCst), 2);
    }

    fn cleanup_request(
        descriptor: crate::AiProviderSessionDescriptor,
        cursor: crate::AiProviderSessionCursor,
    ) -> crate::AiProviderSessionDeletionRequest {
        let now = time::OffsetDateTime::now_utc();
        crate::AiProviderSessionDeletionRequest::new(
            crate::AiProviderSessionCleanupClaim {
                binding_id: Uuid::new_v4(),
                session_id: AiSessionId(Uuid::new_v4()),
                scope: AiScope::new("project", "cleanup-test"),
                descriptor,
                cleanup_worker_id: "cleanup-worker".to_owned(),
                cleanup_generation: 1,
                cleanup_expires_at: now + time::Duration::minutes(1),
                row_version: 1,
            },
            cursor,
        )
    }

    #[tokio::test]
    async fn detached_cleanup_uses_stable_profile_and_cursor_namespace() {
        let registration = registration("2.0.0");
        let counters = Arc::new(Counters::new());
        let provider =
            AiCodexAppServerProvider::new(registration.clone(), pool(counters.clone(), 2, 4));
        let now = time::OffsetDateTime::now_utc();
        let deletion = provider.provider_session_deletion_service(Arc::new(FixedClock::new(now)));
        let cursor = crate::AiProviderSessionCursor::new(
            "codex.app_server.thread.v2",
            "thread-retained-test",
        )
        .expect("retired cursor should validate");
        let retired = crate::AiProviderSessionDescriptor::new(
            ProviderKind::LocalHarness,
            registration.provider_profile_id(),
            "retired-model",
            "f".repeat(64),
            "retired-app-server-protocol",
            "e".repeat(64),
        )
        .expect("retired descriptor should validate");

        deletion
            .delete_or_confirm_absent(&cleanup_request(retired, cursor.clone()))
            .await
            .expect("the stable provider-state namespace should admit cleanup");
        assert_eq!(counters.launches.load(Ordering::SeqCst), 2);
        assert_eq!(counters.deleted_threads.load(Ordering::SeqCst), 1);

        for rejected in [
            crate::AiProviderSessionDescriptor::new(
                ProviderKind::LocalHarness,
                "another-profile",
                registration.logical_model(),
                "a".repeat(64),
                registration.protocol_version(),
                "e".repeat(64),
            )
            .expect("cross-profile descriptor should validate"),
            crate::AiProviderSessionDescriptor::new(
                ProviderKind::OpenAi,
                registration.provider_profile_id(),
                registration.logical_model(),
                "a".repeat(64),
                registration.protocol_version(),
                "e".repeat(64),
            )
            .expect("cross-provider descriptor should validate"),
        ] {
            assert!(matches!(
                deletion
                    .delete_or_confirm_absent(&cleanup_request(rejected, cursor.clone()))
                    .await,
                Err(ProviderError::Rejected)
            ));
        }
        let wrong_cursor =
            crate::AiProviderSessionCursor::new("another.thread.kind", "thread-retained-test")
                .expect("cross-kind cursor should validate");
        let current = crate::AiProviderSessionDescriptor::new(
            ProviderKind::LocalHarness,
            registration.provider_profile_id(),
            registration.logical_model(),
            registration
                .provider_session_fingerprint(ModelReasoningEffort::Unspecified)
                .expect("current fingerprint should validate"),
            registration.protocol_version(),
            "e".repeat(64),
        )
        .expect("current descriptor should validate");
        assert!(matches!(
            deletion
                .delete_or_confirm_absent(&cleanup_request(current, wrong_cursor))
                .await,
            Err(ProviderError::Rejected)
        ));
        assert_eq!(counters.launches.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn empty_retained_thread_binds_exact_dynamic_definitions_before_content() {
        let counters = Arc::new(Counters::new());
        let pool = pool(counters.clone(), 1, 2);
        let binding = binding();
        let cursor = pool
            .create_empty_thread(
                binding,
                dynamic_registration("1.0.0"),
                ModelReasoningEffort::Unspecified,
                vec![dynamic_tool()],
                None,
            )
            .await
            .expect("empty retained thread should create");
        assert_eq!(cursor.kind(), "codex.app_server.thread.v2");
        assert_eq!(counters.created_threads.load(Ordering::SeqCst), 1);
        assert_eq!(counters.created_dynamic_tools.load(Ordering::SeqCst), 1);
        pool.discard_empty_thread(binding, &cursor)
            .await
            .expect("failed durable bind should delete exact empty thread");
        assert_eq!(counters.deleted_threads.load(Ordering::SeqCst), 1);

        assert!(matches!(
            pool.create_empty_thread(
                binding,
                registration("1.0.0"),
                ModelReasoningEffort::Unspecified,
                vec![dynamic_tool()],
                None,
            )
            .await,
            Err(ProviderError::Unsupported)
        ));
    }

    #[tokio::test]
    async fn newly_bound_dynamic_turn_uses_creating_process_without_resume() {
        let counters = Arc::new(Counters::new());
        let pool = pool(counters.clone(), 1, 2);
        let binding = binding();
        let registration = dynamic_registration("1.0.0");
        let cursor = pool
            .create_empty_thread(
                binding,
                registration.clone(),
                ModelReasoningEffort::Unspecified,
                vec![dynamic_tool()],
                None,
            )
            .await
            .expect("retained dynamic thread should create");
        let opened = opened_session(binding, &registration, cursor.clone())
            .activate_newly_bound_empty(binding, &cursor)
            .expect("executor activation should match the exact cursor and run");
        let input = AiCodexAppServerTurnInput::try_from_dynamic_request(dynamic_model_request())
            .expect("dynamic request should convert");
        let events = pool
            .start_bound_dynamic_turn(
                binding,
                registration,
                opened,
                input,
                Arc::new(FakeDynamicResponder),
            )
            .await
            .expect("retained dynamic turn should start")
            .collect::<Vec<_>>()
            .await;
        assert_eq!(events.len(), 7);
        assert!(events.iter().all(Result::is_ok));
        assert_eq!(counters.launches.load(Ordering::SeqCst), 1);
        assert_eq!(counters.created_threads.load(Ordering::SeqCst), 1);
        assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 1);
        assert_eq!(counters.retained_turns.load(Ordering::SeqCst), 0);
        assert_eq!(counters.turns.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn provider_dispatches_executor_marked_session_to_initial_direct_turn() {
        let counters = Arc::new(Counters::new());
        let registration = dynamic_registration("1.0.0");
        let provider =
            AiCodexAppServerProvider::new(registration.clone(), pool(counters.clone(), 1, 2));
        let request = dynamic_model_request();
        let context = provider_context(registration.provider_profile_id(), &request);
        let binding = context
            .run_binding()
            .expect("executor context should carry the exact run binding");
        let descriptor = crate::AiProviderSessionDescriptor::new(
            ProviderKind::LocalHarness,
            registration.provider_profile_id(),
            registration.logical_model(),
            registration
                .provider_session_fingerprint(ModelReasoningEffort::Unspecified)
                .expect("unspecified effort should be admitted"),
            registration.protocol_version(),
            "d".repeat(64),
        )
        .expect("descriptor should validate");
        let cursor = provider
            .create_empty_session(&binding, &descriptor, &request)
            .await
            .expect("provider should create an empty thread");
        let opened = opened_session(binding, &registration, cursor.clone())
            .activate_newly_bound_empty(binding, &cursor)
            .expect("executor should mark only the exact new binding");
        let context = context
            .with_provider_session(opened)
            .expect("opened provider session should match the run context");
        let events = provider
            .stream_with_dynamic_tools(request.into(), context, Arc::new(FakeDynamicResponder))
            .await
            .expect("provider should dispatch initial activation directly")
            .collect::<Vec<_>>()
            .await;
        assert_eq!(events.len(), 7);
        assert_eq!(counters.launches.load(Ordering::SeqCst), 1);
        assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 1);
        assert_eq!(counters.retained_turns.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn capability_bound_session_creates_resumes_and_discards_under_exact_admission() {
        let counters = Arc::new(Counters::new());
        let (registration, capability_binding) =
            capability_registration(ModelReasoningEffort::Unspecified);
        let provider =
            AiCodexAppServerProvider::new(registration.clone(), pool(counters.clone(), 2, 4));
        let request = dynamic_model_request();
        let context = provider_context(registration.provider_profile_id(), &request);
        let run_binding = context
            .run_binding()
            .expect("executor context should carry the exact run binding");
        let descriptor = crate::AiProviderSessionDescriptor::new_with_capability_binding(
            ProviderKind::LocalHarness,
            registration.provider_profile_id(),
            registration.protocol_version(),
            "d".repeat(64),
            &capability_binding,
        )
        .expect("capability-bound descriptor should validate");

        let unadmitted = AiCodexAppServerProvider::new(
            dynamic_registration("1.0.0"),
            pool(Arc::new(Counters::new()), 1, 2),
        );
        assert!(matches!(
            unadmitted
                .create_empty_session(&run_binding, &descriptor, &request)
                .await,
            Err(ProviderError::Rejected)
        ));

        let cursor = provider
            .create_empty_session(&run_binding, &descriptor, &request)
            .await
            .expect("admitted capability-bound session should create");
        let opened =
            opened_session_with_descriptor(run_binding, cursor.clone(), descriptor.clone())
                .activate_newly_bound_empty(run_binding, &cursor)
                .expect("newly bound cursor should activate");
        let first = provider
            .stream_with_dynamic_tools(
                request.clone().into(),
                context
                    .clone()
                    .with_provider_session(opened)
                    .expect("opened session should match the request"),
                Arc::new(FakeDynamicResponder),
            )
            .await
            .expect("first capability-bound turn should start")
            .collect::<Vec<_>>()
            .await;
        assert!(first.iter().all(Result::is_ok));

        let resumed = opened_session_with_descriptor(run_binding, cursor, descriptor.clone());
        let continuation = provider
            .stream_with_dynamic_tools(
                request.clone().into(),
                context
                    .with_provider_session(resumed)
                    .expect("resumed session should match the request"),
                Arc::new(FakeDynamicResponder),
            )
            .await
            .expect("capability-bound retained turn should resume")
            .collect::<Vec<_>>()
            .await;
        assert!(continuation.iter().all(Result::is_ok));

        let cleanup_binding = binding_for_owner(2);
        let cleanup_cursor = provider
            .create_empty_session(&cleanup_binding, &descriptor, &request)
            .await
            .expect("second exact empty session should create");
        provider
            .discard_empty_session(&cleanup_binding, &descriptor, &cleanup_cursor)
            .await
            .expect("failed-bind cleanup should admit the capability fingerprint");
        assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 1);
        assert_eq!(counters.retained_turns.load(Ordering::SeqCst), 1);
        assert_eq!(counters.deleted_threads.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn mixed_read_capabilities_start_newly_bound_dynamic_turn_without_resume() {
        let counters = Arc::new(Counters::new());
        let registration = mixed_registration();
        let provider =
            AiCodexAppServerProvider::new(registration.clone(), pool(counters.clone(), 1, 4));
        let (_catalog, _static_definition, _generated_definition, _generated_plan, request) =
            mixed_read_surface();
        let context = provider_context(registration.provider_profile_id(), &request);
        let binding = context
            .run_binding()
            .expect("executor context should carry the exact run binding");
        let descriptor = crate::AiProviderSessionDescriptor::new(
            ProviderKind::LocalHarness,
            registration.provider_profile_id(),
            registration.logical_model(),
            registration
                .provider_session_fingerprint(ModelReasoningEffort::Unspecified)
                .expect("unspecified effort should be admitted"),
            registration.protocol_version(),
            "d".repeat(64),
        )
        .expect("descriptor should validate");
        let cursor = provider
            .create_empty_session(&binding, &descriptor, &request)
            .await
            .expect("mixed definition set should create a persistent empty thread");
        let opened = opened_session(binding, &registration, cursor.clone())
            .activate_newly_bound_empty(binding, &cursor)
            .expect("newly bound empty activation should match the created cursor");
        let context = context
            .with_provider_session(opened)
            .expect("opened provider session should match the run context");
        counters.tool_free.store(true, Ordering::SeqCst);
        let events = provider
            .stream_with_dynamic_tools(request.into(), context, Arc::new(FakeDynamicResponder))
            .await
            .expect("newly bound mixed turn should start without resume");
        let events = events.collect::<Vec<_>>().await;
        assert!(events.iter().all(Result::is_ok));
        assert_eq!(counters.created_threads.load(Ordering::SeqCst), 1);
        assert_eq!(counters.created_dynamic_tools.load(Ordering::SeqCst), 2);
        assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 1);
        assert_eq!(counters.retained_turns.load(Ordering::SeqCst), 0);
        assert_eq!(counters.turns.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn mixed_read_plan_first_turn_accepts_exact_bootstrap_and_rebuilt_definitions() {
        let counters = Arc::new(Counters::new());
        let registration = mixed_registration();
        let provider =
            AiCodexAppServerProvider::new(registration.clone(), pool(counters.clone(), 1, 4));
        let (catalog, static_definition, generated_definition, _, create_request) =
            mixed_read_surface();
        let rebuilt_static = catalog
            .read_only_model_definition(
                &crate::AiToolId::parse(&static_definition.tool_id)
                    .expect("static tool ID should parse"),
                static_definition.provider_name.clone(),
            )
            .expect("static catalog definition should rebuild identically");
        let rebuilt_generated = catalog
            .query_capability_model_definition(
                &crate::AiToolId::parse(&generated_definition.tool_id)
                    .expect("generated tool ID should parse"),
                generated_definition.provider_name.clone(),
            )
            .expect("generated catalog definition should rebuild identically");
        let mut first_turn = create_request.clone();
        first_turn.instructions = vec![
            "Use the exact registered application tool when it is required to answer the request."
                .to_owned(),
        ];
        first_turn.tools = vec![rebuilt_static, rebuilt_generated];
        let context = provider_context(registration.provider_profile_id(), &first_turn);
        let binding = context
            .run_binding()
            .expect("executor context should carry the exact run binding");
        let descriptor = crate::AiProviderSessionDescriptor::new(
            ProviderKind::LocalHarness,
            registration.provider_profile_id(),
            registration.logical_model(),
            registration
                .provider_session_fingerprint(ModelReasoningEffort::Unspecified)
                .expect("unspecified effort should be admitted"),
            registration.protocol_version(),
            "d".repeat(64),
        )
        .expect("descriptor should validate");
        crate::AiReadOnlyAgentTurnPlan::new_experimental_dynamic_tools(
            crate::AiProviderCallPlan::new_with_read_capabilities(
                ProviderKind::LocalHarness,
                first_turn.clone(),
                crate::AiBudgetReservationRequest {
                    scope: crate::AiScope::new("project", "test"),
                    session_id: binding.session_id(),
                    run_id: binding.run_id(),
                    attempt_id: binding.attempt_id(),
                    lease_generation: binding.lease_generation(),
                    provider_kind: ProviderKind::LocalHarness,
                    model: first_turn.model.clone(),
                    reasoning_effort: first_turn.reasoning_effort,
                    pricing_policy_version: "test-pricing-v1".to_owned(),
                    estimate: crate::AiBudgetAmounts {
                        input_tokens: 1_000,
                        output_tokens: 1_000,
                        tool_units: 0,
                        image_units: 0,
                        cost_microunits: 0,
                        runs: 1,
                    },
                    idempotency_key: "mixed-bootstrap-first-turn".to_owned(),
                    expires_at: time::OffsetDateTime::now_utc() + time::Duration::hours(1),
                },
                vec![crate::AiEgressManifest {
                    provider_profile_id: registration.provider_profile_id().to_owned(),
                    provider_kind: ProviderKind::LocalHarness.as_str().to_owned(),
                    model: first_turn.model.clone(),
                    destination: "local-codex".to_owned(),
                    destination_trust: crate::AiDestinationTrust::Local,
                    capability: crate::AiEgressCapability::ModelInference,
                    scope: crate::AiScope::new("project", "test"),
                    session_id: Some(binding.session_id()),
                    run_id: Some(binding.run_id()),
                    sources: vec![crate::AiDataSourceRef {
                        kind: "message".to_owned(),
                        reference: "synthetic".to_owned(),
                        classification: crate::DataClassification::Public,
                        trust: crate::AiSourceTrust::UserProvided,
                    }],
                    estimated_bytes: first_turn.conservative_egress_bytes(),
                    estimated_tokens: 100,
                    attachment_count: 0,
                    purpose: "test".to_owned(),
                    retention: "none".to_owned(),
                    residency: None,
                    policy_version: "test".to_owned(),
                    consent_reference: None,
                }],
                "mixed-bootstrap-first-turn",
                &catalog,
                &{
                    let mut static_policy =
                        crate::AiToolPolicySet::new(crate::ToolMaturity::ReadOnly);
                    static_policy.bind(crate::AiToolPolicyBinding {
                        tool_id: crate::AiToolId::parse(&static_definition.tool_id)
                            .expect("static tool ID should parse"),
                        fingerprint: static_definition.fingerprint.clone(),
                        enabled: true,
                    });
                    static_policy
                },
                &{
                    let generated_capability = catalog
                        .query_capabilities()
                        .find(|capability| capability.id().as_str() == generated_definition.tool_id)
                        .expect("generated capability should be registered");
                    let mut generated_targets = crate::AiGeneratedGraphqlTargetPolicySet::new();
                    generated_targets
                        .bind(
                            crate::AiGeneratedGraphqlTargetPolicyBinding::new(
                                generated_capability.target_id().clone(),
                                generated_capability.finished_schema_fingerprint(),
                                generated_capability.semantic_catalog_fingerprint(),
                            )
                            .expect("generated target binding should validate")
                            .allow_queries(),
                        )
                        .expect("generated target should bind");
                    generated_targets
                },
            )
            .expect("mixed static and generated read plan should validate"),
            crate::AiToolResultEgressRoute::new(
                "canonical-codex-profile",
                "sandboxed-local-harness",
                crate::AiDestinationTrust::Local,
                "answer-with-registered-tool",
                "provider-session",
                "canonical-egress-v1",
            )
            .expect("mixed result route should validate"),
            crate::AiResolvedRuleSet::new(
                crate::AiScope::new("project", "test"),
                crate::AiRuleConstraints {
                    enabled: true,
                    maximum_classification: crate::DataClassification::Restricted,
                    maximum_tool_maturity: crate::ToolMaturity::ReadOnly,
                    approval_requirement: crate::AiRuleApprovalRequirement::DescriptorPolicy,
                    allowed_tool_fingerprints: None,
                    allowed_provider_kinds: None,
                    allowed_provider_capabilities: None,
                    allow_provider_retention: true,
                    allow_byok: false,
                    budget: crate::AiRuleBudgetCeilings {
                        maximum_steps: Some(32),
                        maximum_duration_seconds: Some(3_600),
                        maximum_output_tokens: Some(100_000),
                        maximum_cost_microunits: Some(100_000_000),
                        maximum_provider_calls: Some(16),
                        maximum_tool_units: Some(1_000),
                        maximum_web_search_calls: Some(4),
                        maximum_image_units: Some(1_000),
                    },
                },
                Vec::new(),
            )
            .expect("mixed rule set should validate"),
            false,
        )
        .expect("mixed experimental dynamic-tool plan should validate")
        .with_provider_session(
            crate::AiProviderSessionTurnPlan::new(descriptor.clone(), "d".repeat(64))
                .expect("provider-session plan should validate"),
        )
        .expect("provider-session plan should match the mixed retained call");

        let cursor = provider
            .create_empty_session(&binding, &descriptor, &create_request)
            .await
            .expect("mixed definition set should create a persistent empty thread");
        let opened = opened_session(binding, &registration, cursor.clone())
            .activate_newly_bound_empty(binding, &cursor)
            .expect("newly bound empty activation should match the created cursor");
        counters.tool_free.store(true, Ordering::SeqCst);
        let events = provider
            .stream_with_dynamic_tools(
                first_turn.into(),
                context
                    .with_provider_session(opened)
                    .expect("opened provider session should match the run context"),
                Arc::new(FakeDynamicResponder),
            )
            .await
            .expect("exact bootstrap copy and rebuilt canonical definitions should start once");
        let events = events.collect::<Vec<_>>().await;
        assert!(events.iter().all(Result::is_ok));
        assert_eq!(counters.created_threads.load(Ordering::SeqCst), 1);
        assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 1);
        assert_eq!(counters.retained_turns.load(Ordering::SeqCst), 0);
        assert_eq!(counters.turns.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn mixed_read_plan_creates_newly_bound_generated_call_and_resumes() {
        let counters = Arc::new(Counters::new());
        let registration = mixed_registration();
        let provider =
            AiCodexAppServerProvider::new(registration.clone(), pool(counters.clone(), 1, 4));
        let (catalog, static_definition, generated_definition, generated_plan, request) =
            mixed_read_surface();
        let context = provider_context(registration.provider_profile_id(), &request);
        let binding = context
            .run_binding()
            .expect("executor context should carry the exact run binding");
        let mut static_policy = crate::AiToolPolicySet::new(crate::ToolMaturity::ReadOnly);
        static_policy.bind(crate::AiToolPolicyBinding {
            tool_id: crate::AiToolId::parse(&static_definition.tool_id)
                .expect("static tool ID should parse"),
            fingerprint: static_definition.fingerprint.clone(),
            enabled: true,
        });
        let generated_capability = catalog
            .query_capabilities()
            .find(|capability| capability.id().as_str() == generated_definition.tool_id)
            .expect("generated capability should be registered");
        let mut generated_targets = crate::AiGeneratedGraphqlTargetPolicySet::new();
        generated_targets
            .bind(
                crate::AiGeneratedGraphqlTargetPolicyBinding::new(
                    generated_capability.target_id().clone(),
                    generated_capability.finished_schema_fingerprint(),
                    generated_capability.semantic_catalog_fingerprint(),
                )
                .expect("generated target binding should validate")
                .allow_queries(),
            )
            .expect("generated target should bind");
        let scope = crate::AiScope::new("project", "test");
        let budget = crate::AiBudgetReservationRequest {
            scope: scope.clone(),
            session_id: binding.session_id(),
            run_id: binding.run_id(),
            attempt_id: binding.attempt_id(),
            lease_generation: binding.lease_generation(),
            provider_kind: ProviderKind::LocalHarness,
            model: request.model.clone(),
            reasoning_effort: request.reasoning_effort,
            pricing_policy_version: "test-pricing-v1".to_owned(),
            estimate: crate::AiBudgetAmounts {
                input_tokens: 1_000,
                output_tokens: 1_000,
                tool_units: 0,
                image_units: 0,
                cost_microunits: 0,
                runs: 1,
            },
            idempotency_key: "mixed-read-plan".to_owned(),
            expires_at: time::OffsetDateTime::now_utc() + time::Duration::hours(1),
        };
        let manifest = crate::AiEgressManifest {
            provider_profile_id: registration.provider_profile_id().to_owned(),
            provider_kind: ProviderKind::LocalHarness.as_str().to_owned(),
            model: request.model.clone(),
            destination: "local-codex".to_owned(),
            destination_trust: crate::AiDestinationTrust::Local,
            capability: crate::AiEgressCapability::ModelInference,
            scope,
            session_id: Some(binding.session_id()),
            run_id: Some(binding.run_id()),
            sources: vec![crate::AiDataSourceRef {
                kind: "message".to_owned(),
                reference: "synthetic".to_owned(),
                classification: crate::DataClassification::Public,
                trust: crate::AiSourceTrust::UserProvided,
            }],
            estimated_bytes: request.conservative_egress_bytes(),
            estimated_tokens: 100,
            attachment_count: 0,
            purpose: "test".to_owned(),
            retention: "none".to_owned(),
            residency: None,
            policy_version: "test".to_owned(),
            consent_reference: None,
        };
        crate::AiProviderCallPlan::new_with_read_capabilities(
            ProviderKind::LocalHarness,
            request.clone(),
            budget,
            vec![manifest],
            "mixed-read-plan",
            &catalog,
            &static_policy,
            &generated_targets,
        )
        .expect("mixed static and generated read plan should validate");

        let descriptor = crate::AiProviderSessionDescriptor::new(
            ProviderKind::LocalHarness,
            registration.provider_profile_id(),
            registration.logical_model(),
            registration
                .provider_session_fingerprint(ModelReasoningEffort::Unspecified)
                .expect("unspecified effort should be admitted"),
            registration.protocol_version(),
            "d".repeat(64),
        )
        .expect("descriptor should validate");
        let cursor = provider
            .create_empty_session(&binding, &descriptor, &request)
            .await
            .expect("mixed definition set should create a persistent empty thread");
        let opened = opened_session(binding, &registration, cursor.clone())
            .activate_newly_bound_empty(binding, &cursor)
            .expect("newly bound empty activation should match the created cursor");
        *counters
            .dynamic_arguments
            .lock()
            .expect("dynamic argument fixture should not be poisoned") =
            Some(generated_plan.clone());
        let context = context
            .with_provider_session(opened)
            .expect("opened provider session should match the run context");
        let responder = MixedDynamicResponder {
            generated: generated_definition.clone(),
            plan: generated_plan,
        };
        let events = provider
            .stream_with_dynamic_tools(request.clone().into(), context, Arc::new(responder))
            .await
            .expect("newly bound generated-query turn should start once");
        let events = events.collect::<Vec<_>>().await;
        assert!(events.iter().all(Result::is_ok));
        assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 1);
        assert_eq!(counters.retained_turns.load(Ordering::SeqCst), 0);

        let resumed = opened_session(binding, &registration, cursor);
        let resume_input = AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
            request,
            registration.bootstrap_instructions(),
        )
        .expect("later turn should reuse the frozen mixed definitions");
        let events = provider
            .pool
            .start_retained_dynamic_turn(
                binding,
                registration,
                resumed,
                resume_input,
                Arc::new(FakeDynamicResponder),
            )
            .await
            .expect("later turn should resume the same frozen thread");
        let events = events.collect::<Vec<_>>().await;
        assert!(events.iter().all(Result::is_ok));
        assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 1);
        assert_eq!(counters.retained_turns.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn newly_bound_turn_reports_content_free_activation_phase() {
        let counters = Arc::new(Counters::new());
        let registration = mixed_registration();
        let pool = pool(counters.clone(), 1, 2);
        let binding = binding();
        let (_, _, _, _, request) = mixed_read_surface();
        let cursor = pool
            .create_empty_thread(
                binding,
                registration.clone(),
                request.reasoning_effort,
                request.tools.clone(),
                None,
            )
            .await
            .expect("mixed empty thread should create");
        let opened = opened_session(binding, &registration, cursor.clone())
            .activate_newly_bound_empty(binding, &cursor)
            .expect("activation should validate");
        let mut mismatched = request.clone();
        mismatched.model = "other-model".to_owned();
        let mismatched_input = AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
            mismatched,
            registration.bootstrap_instructions(),
        )
        .expect("structurally valid model swap should convert");
        assert!(matches!(
            pool.start_bound_dynamic_turn(
                binding,
                registration.clone(),
                opened.clone(),
                mismatched_input,
                Arc::new(FakeDynamicResponder),
            )
            .await,
            Err(ProviderError::NewlyBoundTurnRejected(
                crate::AiCodexBoundTurnRejection::ModelMismatch
            ))
        ));

        let other_registration = dynamic_registration("2.0.0");
        let swapped_session = opened_session(binding, &other_registration, cursor.clone())
            .activate_newly_bound_empty(binding, &cursor)
            .expect("crate marker alone is not registration proof");
        let input = AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
            request.clone(),
            registration.bootstrap_instructions(),
        )
        .expect("exact mixed input should convert");
        assert!(matches!(
            pool.start_bound_dynamic_turn(
                binding,
                registration.clone(),
                swapped_session,
                input,
                Arc::new(FakeDynamicResponder),
            )
            .await,
            Err(ProviderError::NewlyBoundTurnRejected(
                crate::AiCodexBoundTurnRejection::OpenedSessionMismatch
            ))
        ));

        let empty_bootstrap_input = AiCodexAppServerTurnInput::try_from_dynamic_request(request)
            .expect("empty-instruction dynamic input should convert");
        assert!(matches!(
            pool.start_bound_dynamic_turn(
                binding,
                registration,
                opened,
                empty_bootstrap_input,
                Arc::new(FakeDynamicResponder),
            )
            .await,
            Err(ProviderError::NewlyBoundTurnRejected(
                crate::AiCodexBoundTurnRejection::BootstrapFingerprintMismatch
            ))
        ));
        assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 0);
        let encoded = format!(
            "{}",
            crate::AiCodexBoundTurnRejection::FrozenDefinitionMismatch
        );
        assert_eq!(encoded, "codex_bound_turn_frozen_definition_mismatch");
        assert!(!encoded.contains("cursor"));
        assert!(!encoded.contains("prompt"));
    }

    #[tokio::test]
    async fn provider_dispatches_tool_free_newly_bound_session_directly() {
        let counters = Arc::new(Counters::new());
        let registration = registration("1.0.0");
        let provider =
            AiCodexAppServerProvider::new(registration.clone(), pool(counters.clone(), 1, 2));
        let mut request = model_request();
        request.continuation_mode = ModelContinuationMode::ProviderRetained;
        request.instructions.clear();
        let context = provider_context(registration.provider_profile_id(), &request);
        let binding = context
            .run_binding()
            .expect("executor context should carry the exact run binding");
        let descriptor = crate::AiProviderSessionDescriptor::new(
            ProviderKind::LocalHarness,
            registration.provider_profile_id(),
            registration.logical_model(),
            registration
                .provider_session_fingerprint(ModelReasoningEffort::Unspecified)
                .expect("unspecified effort should be admitted"),
            registration.protocol_version(),
            "d".repeat(64),
        )
        .expect("descriptor should validate");
        let cursor = provider
            .create_empty_session(&binding, &descriptor, &request)
            .await
            .expect("provider should create a tool-free empty thread");
        let opened = opened_session(binding, &registration, cursor.clone())
            .activate_newly_bound_empty(binding, &cursor)
            .expect("executor should mark only the exact new binding");
        let context = context
            .with_provider_session(opened)
            .expect("opened provider session should match the run context");
        let events = provider
            .stream(request.into(), context)
            .await
            .expect("provider should dispatch tool-free activation directly")
            .collect::<Vec<_>>()
            .await;
        assert_eq!(events.len(), 4);
        assert_eq!(counters.launches.load(Ordering::SeqCst), 1);
        assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 1);
        assert_eq!(counters.retained_turns.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn newly_bound_tool_free_activation_is_exact_and_one_shot() {
        let counters = Arc::new(Counters::new());
        let pool = pool(counters.clone(), 2, 3);
        let binding = binding();
        let registration = registration("1.0.0");
        let cursor = pool
            .create_empty_thread(
                binding,
                registration.clone(),
                ModelReasoningEffort::Unspecified,
                Vec::new(),
                None,
            )
            .await
            .expect("empty retained thread should create");
        let opened = opened_session(binding, &registration, cursor.clone())
            .activate_newly_bound_empty(binding, &cursor)
            .expect("executor activation should match");
        let replay = opened.clone();
        let events = pool
            .start_bound_turn(binding, registration.clone(), opened, turn())
            .await
            .expect("initial bound turn should start directly")
            .collect::<Vec<_>>()
            .await;
        assert_eq!(events.len(), 4);
        assert_eq!(counters.launches.load(Ordering::SeqCst), 1);
        assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 1);
        assert_eq!(counters.retained_turns.load(Ordering::SeqCst), 0);
        assert!(matches!(
            pool.start_bound_turn(binding, registration, replay, turn())
                .await,
            Err(ProviderError::NewlyBoundTurnRejected(
                crate::AiCodexBoundTurnRejection::ActivationUnavailable
            ))
        ));
    }

    #[tokio::test]
    async fn newly_bound_activation_rejects_cursor_process_and_tool_swaps() {
        let counters = Arc::new(Counters::new());
        let primary_pool = pool(counters.clone(), 2, 3);
        let binding = binding();
        let registration = dynamic_registration("1.0.0");
        let created = primary_pool
            .create_empty_thread(
                binding,
                registration.clone(),
                ModelReasoningEffort::Unspecified,
                vec![dynamic_tool()],
                None,
            )
            .await
            .expect("empty retained thread should create");
        let other_binding = AiProviderRunBinding::new_for_principal_reference(
            binding.session_id(),
            binding.run_id(),
            binding.attempt_id(),
            binding.lease_generation(),
            &principal_reference_for_owner(2),
        )
        .expect("same fence with another owner should construct for rejection testing");
        assert!(matches!(
            opened_session(binding, &registration, created.clone())
                .activate_newly_bound_empty(other_binding, &created),
            Err(crate::AiError::Conflict)
        ));
        let swapped = crate::AiProviderSessionCursor::new(
            "codex.app_server.thread.v2",
            "thread-retained-swapped",
        )
        .expect("swapped cursor should be structurally valid");
        let opened = opened_session(binding, &registration, swapped.clone())
            .activate_newly_bound_empty(binding, &swapped)
            .expect("crate marker alone is not the process correlation proof");
        let input = AiCodexAppServerTurnInput::try_from_dynamic_request(dynamic_model_request())
            .expect("dynamic input should validate");
        assert!(matches!(
            primary_pool
                .start_bound_dynamic_turn(
                    binding,
                    registration.clone(),
                    opened,
                    input,
                    Arc::new(FakeDynamicResponder),
                )
                .await,
            Err(ProviderError::NewlyBoundTurnRejected(
                crate::AiCodexBoundTurnRejection::CursorFingerprintMismatch
            ))
        ));
        assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 0);

        let other_counters = Arc::new(Counters::new());
        let other_pool = pool(other_counters.clone(), 1, 2);
        let opened = opened_session(binding, &registration, created.clone())
            .activate_newly_bound_empty(binding, &created)
            .expect("exact activation should validate");
        assert!(matches!(
            other_pool
                .start_bound_dynamic_turn(
                    binding,
                    registration,
                    opened,
                    AiCodexAppServerTurnInput::try_from_dynamic_request(dynamic_model_request())
                        .expect("dynamic input should validate"),
                    Arc::new(FakeDynamicResponder),
                )
                .await,
            Err(ProviderError::NewlyBoundTurnRejected(
                crate::AiCodexBoundTurnRejection::ProcessBindingMissing
            ))
        ));
        assert_eq!(other_counters.launches.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn later_run_resumes_committed_cursor_on_a_new_process() {
        let counters = Arc::new(Counters::new());
        let pool = pool(counters.clone(), 1, 2);
        let later_binding = binding_for_owner(1);
        let registration = reasoning_registration("1.0.0", true);
        let cursor = crate::AiProviderSessionCursor::new(
            "codex.app_server.thread.v2",
            "thread-retained-test",
        )
        .expect("committed cursor should validate");
        let opened = opened_session_with_effort(
            later_binding,
            &registration,
            cursor,
            ModelReasoningEffort::Max,
        );
        let mut request = dynamic_model_request();
        request.reasoning_effort = ModelReasoningEffort::Max;
        let input = AiCodexAppServerTurnInput::try_from_dynamic_request(request)
            .expect("dynamic input should validate");
        let events = pool
            .start_retained_dynamic_turn(
                later_binding,
                registration,
                opened,
                input,
                Arc::new(FakeDynamicResponder),
            )
            .await
            .expect("later retained claim should use resume path")
            .collect::<Vec<_>>()
            .await;
        assert_eq!(events.len(), 7);
        assert_eq!(counters.launches.load(Ordering::SeqCst), 1);
        assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 0);
        assert_eq!(counters.retained_turns.load(Ordering::SeqCst), 1);
        assert_eq!(
            counters
                .reasoning_efforts
                .lock()
                .expect("reasoning-effort fixture should not be poisoned")
                .as_slice(),
            &[ModelReasoningEffort::Max]
        );
    }

    #[tokio::test]
    async fn newly_bound_activation_rejects_changed_frozen_tool_definition() {
        let counters = Arc::new(Counters::new());
        let pool = pool(counters.clone(), 1, 2);
        let binding = binding();
        let registration = dynamic_registration("1.0.0");
        let cursor = pool
            .create_empty_thread(
                binding,
                registration.clone(),
                ModelReasoningEffort::Unspecified,
                vec![dynamic_tool()],
                None,
            )
            .await
            .expect("empty dynamic thread should create");
        let opened = opened_session(binding, &registration, cursor.clone())
            .activate_newly_bound_empty(binding, &cursor)
            .expect("exact activation should validate");
        let mut request = dynamic_model_request();
        request.tools[0].description = "Changed after durable binding.".to_owned();
        let changed = AiCodexAppServerTurnInput::try_from_dynamic_request(request)
            .expect("changed definition remains structurally valid");
        assert!(matches!(
            pool.start_bound_dynamic_turn(
                binding,
                registration,
                opened,
                changed,
                Arc::new(FakeDynamicResponder),
            )
            .await,
            Err(ProviderError::NewlyBoundTurnRejected(
                crate::AiCodexBoundTurnRejection::FrozenDefinitionMismatch
            ))
        ));
        assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn close_before_newly_bound_turn_prevents_business_content() {
        let counters = Arc::new(Counters::new());
        let pool = pool(counters.clone(), 1, 2);
        let binding = binding();
        let registration = reasoning_registration("1.0.0", false);
        let cursor = pool
            .create_empty_thread(
                binding,
                registration.clone(),
                ModelReasoningEffort::High,
                Vec::new(),
                None,
            )
            .await
            .expect("empty thread should create");
        let opened = opened_session_with_effort(
            binding,
            &registration,
            cursor.clone(),
            ModelReasoningEffort::High,
        )
        .activate_newly_bound_empty(binding, &cursor)
        .expect("activation should validate");
        assert_eq!(
            pool.close_run(&binding, AiProviderRunCloseReason::Cancelled)
                .await
                .expect("exact cancellation should close the process"),
            AiProviderRunCloseOutcome::Closed
        );
        assert!(matches!(
            pool.start_bound_turn(
                binding,
                registration,
                opened,
                turn_with_effort(ModelReasoningEffort::High),
            )
            .await,
            Err(ProviderError::NewlyBoundTurnRejected(
                crate::AiCodexBoundTurnRejection::ProcessBindingMissing
            ))
        ));
        assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 0);
        assert_eq!(counters.turns.load(Ordering::SeqCst), 0);
        assert_eq!(
            counters
                .reasoning_efforts
                .lock()
                .expect("reasoning-effort fixture should not be poisoned")
                .as_slice(),
            &[ModelReasoningEffort::High]
        );
    }

    #[test]
    fn tool_free_turn_accepts_an_entity_reference_marker() {
        let mut request = model_request();
        request.input.push(ModelInputBlock::Json {
            value: json!({
                "type": "entity_reference",
                "status": "unavailable",
                "reference": {"kind": "record", "id": "r-1"}
            }),
        });
        let input = AiCodexAppServerTurnInput::try_from_model_request(request)
            .expect("entity reference markers should be accepted as text");
        assert!(input.input()[1].contains("unavailable"));
    }

    #[test]
    fn model_request_conversion_is_closed_and_preserves_authority_boundaries() {
        let converted = AiCodexAppServerTurnInput::try_from_model_request(model_request())
            .expect("text-only request should convert");
        assert_eq!(converted.instructions(), &["trusted"]);
        assert_eq!(converted.input(), &["hello"]);
        assert!(!format!("{converted:?}").contains("trusted"));
        assert!(!format!("{converted:?}").contains("hello"));

        let mut json = model_request();
        json.input = vec![ModelInputBlock::Json {
            value: json!({"unreviewed": true}),
        }];
        assert!(matches!(
            AiCodexAppServerTurnInput::try_from_model_request(json),
            Err(ProviderError::Unsupported)
        ));

        let mut retained = model_request();
        retained.continuation_mode = ModelContinuationMode::ProviderRetained;
        assert!(matches!(
            AiCodexAppServerTurnInput::try_from_model_request(retained.clone()),
            Err(ProviderError::Unsupported)
        ));
        retained.instructions.clear();
        AiCodexAppServerTurnInput::try_from_retained_model_request(
            retained,
            &bootstrap_instructions(),
        )
        .expect("tool-free retained initial input should use its explicit converter");

        let mut reasoning = model_request();
        reasoning.reasoning_summary = ModelReasoningSummaryRequest::auto(1_024)
            .expect("test summary request should validate");
        assert!(matches!(
            AiCodexAppServerTurnInput::try_from_model_request(reasoning),
            Err(ProviderError::Unsupported)
        ));
    }

    #[tokio::test]
    async fn provider_rejects_profile_swap_before_process_launch() {
        let counters = Arc::new(Counters::new());
        let provider =
            AiCodexAppServerProvider::new(registration("1.0.0"), pool(counters.clone(), 1, 2));
        let request = model_request();
        let context = provider_context("another-profile", &request);
        assert!(matches!(
            provider.stream(request.into(), context).await,
            Err(ProviderError::EgressDenied)
        ));
        assert_eq!(counters.launches.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn provider_rejects_retained_effort_swap_before_execution() {
        let counters = Arc::new(Counters::new());
        let registration = reasoning_registration("1.0.0", false);
        let provider =
            AiCodexAppServerProvider::new(registration.clone(), pool(counters.clone(), 1, 4));
        let mut request = model_request();
        request.continuation_mode = ModelContinuationMode::ProviderRetained;
        request.instructions.clear();
        request.reasoning_effort = ModelReasoningEffort::High;
        let base_context = provider_context(registration.provider_profile_id(), &request);
        let binding = base_context
            .run_binding()
            .expect("provider context should carry its exact binding");
        let descriptor = |effort| {
            crate::AiProviderSessionDescriptor::new(
                ProviderKind::LocalHarness,
                registration.provider_profile_id(),
                registration.logical_model(),
                registration
                    .provider_session_fingerprint(effort)
                    .expect("reviewed effort should fingerprint"),
                registration.protocol_version(),
                "d".repeat(64),
            )
            .expect("provider-session descriptor should validate")
        };

        assert!(matches!(
            provider
                .create_empty_session(&binding, &descriptor(ModelReasoningEffort::Low), &request,)
                .await,
            Err(ProviderError::Rejected)
        ));
        assert_eq!(counters.launches.load(Ordering::SeqCst), 0);

        let cursor = provider
            .create_empty_session(&binding, &descriptor(ModelReasoningEffort::High), &request)
            .await
            .expect("exact effort should create an empty retained thread");
        let wrong = opened_session_with_effort(
            binding,
            &registration,
            cursor.clone(),
            ModelReasoningEffort::Low,
        )
        .activate_newly_bound_empty(binding, &cursor)
        .expect("synthetic wrong-effort claim should activate structurally");
        assert!(matches!(
            provider
                .stream(
                    request.clone().into(),
                    base_context
                        .clone()
                        .with_provider_session(wrong)
                        .expect("session should match the context binding"),
                )
                .await,
            Err(ProviderError::Rejected)
        ));
        assert_eq!(counters.turns.load(Ordering::SeqCst), 0);

        let exact = opened_session_with_effort(
            binding,
            &registration,
            cursor.clone(),
            ModelReasoningEffort::High,
        )
        .activate_newly_bound_empty(binding, &cursor)
        .expect("exact effort claim should activate");
        let first = provider
            .stream(
                request.clone().into(),
                base_context
                    .clone()
                    .with_provider_session(exact)
                    .expect("session should match the context binding"),
            )
            .await
            .expect("exact newly-bound effort should start")
            .collect::<Vec<_>>()
            .await;
        assert!(first.iter().all(Result::is_ok));

        let resumed =
            opened_session_with_effort(binding, &registration, cursor, ModelReasoningEffort::High);
        let continuation = provider
            .stream(
                request.into(),
                base_context
                    .with_provider_session(resumed)
                    .expect("resumed session should match the context binding"),
            )
            .await
            .expect("exact retained effort should resume")
            .collect::<Vec<_>>()
            .await;
        assert!(continuation.iter().all(Result::is_ok));
        assert_eq!(
            counters
                .reasoning_efforts
                .lock()
                .expect("reasoning-effort fixture should not be poisoned")
                .as_slice(),
            &[
                ModelReasoningEffort::High,
                ModelReasoningEffort::High,
                ModelReasoningEffort::High,
            ]
        );
    }

    #[tokio::test]
    async fn experimental_dynamic_tools_are_explicit_and_process_bounded() {
        let counters = Arc::new(Counters::new());
        let request = dynamic_model_request();
        let context = provider_context("profile-1", &request);
        let disabled =
            AiCodexAppServerProvider::new(registration("1.0.0"), pool(counters.clone(), 1, 2));
        assert!(matches!(
            disabled
                .stream_with_dynamic_tools(
                    request.clone().into(),
                    context.clone(),
                    Arc::new(FakeDynamicResponder),
                )
                .await,
            Err(ProviderError::Unsupported)
        ));
        assert_eq!(counters.launches.load(Ordering::SeqCst), 0);

        let unverified = AiCodexAppServerProvider::new(
            dynamic_registration("1.0.0"),
            AiCodexAppServerRunPool::new(
                Arc::new(TextOnlyFactory),
                AiCodexAppServerRunLimits::default(),
            ),
        );
        assert!(matches!(
            unverified
                .stream_with_dynamic_tools(
                    request.clone().into(),
                    context.clone(),
                    Arc::new(FakeDynamicResponder),
                )
                .await,
            Err(ProviderError::Unsupported)
        ));

        let enabled = AiCodexAppServerProvider::new(
            dynamic_registration("1.0.0"),
            pool(counters.clone(), 1, 2),
        );
        let events = enabled
            .stream_with_dynamic_tools(request.into(), context, Arc::new(FakeDynamicResponder))
            .await
            .expect("explicit dynamic turn should start")
            .collect::<Vec<_>>()
            .await;
        assert_eq!(events.len(), 7);
        assert!(events.iter().all(Result::is_ok));
        assert_eq!(counters.launches.load(Ordering::SeqCst), 1);
        assert_eq!(counters.turns.load(Ordering::SeqCst), 1);
    }

    /// A dynamic tool call that has not been answered is outside the measured
    /// interrupt evidence, so the adapter refuses to report settlement.
    struct BlockingDynamicResponder {
        entered: Arc<tokio::sync::Notify>,
    }

    #[async_trait]
    impl ProviderDynamicToolResponder for BlockingDynamicResponder {
        async fn respond(
            &self,
            _call: ProviderDynamicToolCall,
        ) -> Result<ProviderDynamicToolResult, ProviderError> {
            self.entered.notify_one();
            std::future::pending::<()>().await;
            Err(ProviderError::Rejected)
        }
    }

    #[tokio::test]
    async fn invalid_dynamic_call_counter_forwards_and_preserves_interrupt_fences() {
        struct RejectionResponder {
            entry: Arc<RunEntry>,
        }
        #[async_trait]
        impl ProviderDynamicToolResponder for RejectionResponder {
            async fn respond(
                &self,
                _: ProviderDynamicToolCall,
            ) -> Result<ProviderDynamicToolResult, ProviderError> {
                panic!("rejected arguments cannot enter execution")
            }
            async fn reject_invalid_arguments(
                &self,
                call: crate::ProviderInvalidDynamicToolCall,
            ) -> Result<ProviderDynamicToolResult, ProviderError> {
                assert_eq!(
                    self.entry
                        .dynamic_tool_calls_in_flight
                        .load(Ordering::SeqCst),
                    1
                );
                ProviderDynamicToolResult::persisted(
                    call.call_id().to_owned(),
                    call.tool_id().to_owned(),
                    crate::AiApplicationToolFailureEnvelope::new(
                        crate::AiApplicationToolFailureCode::InvalidArguments,
                    )
                    .to_json(),
                )
            }
        }
        let pool = pool(Arc::new(Counters::new()), 1, 2);
        let request = dynamic_model_request();
        let binding = provider_context("profile-1", &request)
            .run_binding()
            .unwrap();
        let entry = pool
            .entry(binding, dynamic_registration("1.0.0"))
            .await
            .unwrap();
        let responder = DynamicToolCallCounter::wrap(
            &entry,
            Arc::new(RejectionResponder {
                entry: entry.clone(),
            }),
        );
        let call = crate::ProviderInvalidDynamicToolCall::from_definition(
            "turn-reject",
            "call-reject",
            &dynamic_tool(),
            json!({"Limit":false}),
        )
        .unwrap();
        let result = responder
            .reject_invalid_arguments(call.clone())
            .await
            .unwrap();
        assert_eq!(result.call_id(), call.call_id());
        assert_eq!(entry.dynamic_tool_calls_in_flight.load(Ordering::SeqCst), 0);
        assert!(
            !entry
                .dynamic_tool_call_after_interrupt
                .load(Ordering::SeqCst)
        );
        entry.interrupt_started.store(true, Ordering::SeqCst);
        responder.reject_invalid_arguments(call).await.unwrap();
        assert_eq!(entry.dynamic_tool_calls_in_flight.load(Ordering::SeqCst), 0);
        assert!(
            entry
                .dynamic_tool_call_after_interrupt
                .load(Ordering::SeqCst)
        );
    }

    #[tokio::test]
    async fn unresolved_dynamic_tool_call_keeps_the_interrupt_unsettled() {
        let counters = Arc::new(Counters::new());
        let provider: Arc<dyn AiProvider> = Arc::new(AiCodexAppServerProvider::new(
            dynamic_registration("1.0.0"),
            pool(counters.clone(), 1, 2),
        ));
        let request = dynamic_model_request();
        let context = provider_context("profile-1", &request);
        let binding = context
            .run_binding()
            .expect("test context should carry the exact run binding");
        let entered = Arc::new(tokio::sync::Notify::new());
        let responder = Arc::new(BlockingDynamicResponder {
            entered: entered.clone(),
        });
        let started = tokio::spawn({
            let provider = provider.clone();
            async move {
                let _ = provider
                    .stream_with_dynamic_tools(request.into(), context, responder)
                    .await;
            }
        });
        entered.notified().await;

        assert_eq!(
            provider
                .interrupt_run(&binding)
                .await
                .expect("interrupt should dispatch"),
            AiProviderRunInterruptOutcome::Requested
        );

        started.abort();
        let _ = started.await;
        assert_eq!(counters.interrupts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn resolved_dynamic_tool_call_has_no_unresolved_adapter_work() {
        let counters = Arc::new(Counters::new());
        let provider: Arc<dyn AiProvider> = Arc::new(AiCodexAppServerProvider::new(
            dynamic_registration("1.0.0"),
            pool(counters.clone(), 1, 2),
        ));
        let request = dynamic_model_request();
        let context = provider_context("profile-1", &request);
        let binding = context
            .run_binding()
            .expect("test context should carry the exact run binding");
        let active = provider
            .stream_with_dynamic_tools(request.into(), context, Arc::new(FakeDynamicResponder))
            .await
            .expect("dynamic provider turn should start");

        // The turn answered its dynamic tool call before interruption, so the
        // adapter has no unresolved tool work. The coordinator's independent
        // durable-output leg will still demote this settlement before retaining
        // a binding that persisted tool traffic.
        assert_eq!(
            provider
                .interrupt_run(&binding)
                .await
                .expect("interrupt should dispatch"),
            AiProviderRunInterruptOutcome::RequestedSettled
        );
        drop(active);
    }

    #[tokio::test]
    async fn active_dynamic_turn_uses_exact_interrupt_and_close_lifecycle() {
        let counters = Arc::new(Counters::new());
        counters.pending.store(true, Ordering::SeqCst);
        let provider: Arc<dyn AiProvider> = Arc::new(AiCodexAppServerProvider::new(
            dynamic_registration("1.0.0"),
            pool(counters.clone(), 1, 2),
        ));
        let request = dynamic_model_request();
        let context = provider_context("profile-1", &request);
        let binding = context
            .run_binding()
            .expect("test context should carry the exact run binding");
        let active = provider
            .stream_with_dynamic_tools(request.into(), context, Arc::new(FakeDynamicResponder))
            .await
            .expect("dynamic provider turn should start");
        // No dynamic tool call was dispatched, so this interrupt is inside the
        // measured evidence and reports settlement.
        assert_eq!(
            provider
                .interrupt_run(&binding)
                .await
                .expect("dynamic interrupt should dispatch"),
            AiProviderRunInterruptOutcome::RequestedSettled
        );
        assert_eq!(
            provider
                .close_run(&binding, AiProviderRunCloseReason::Cancelled)
                .await
                .expect("dynamic close should dispatch"),
            AiProviderRunCloseOutcome::Closed
        );
        drop(active);
        assert_eq!(counters.interrupts.load(Ordering::SeqCst), 1);
        assert_eq!(counters.shutdowns.load(Ordering::SeqCst), 1);
        assert_eq!(counters.kills.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn provider_trait_dispatches_exact_interrupt_and_terminal_close() {
        let counters = Arc::new(Counters::new());
        counters.pending.store(true, Ordering::SeqCst);
        let provider: Arc<dyn AiProvider> = Arc::new(AiCodexAppServerProvider::new(
            registration("1.0.0"),
            pool(counters.clone(), 1, 2),
        ));
        let request = model_request();
        let context = provider_context("profile-1", &request);
        let binding = context
            .run_binding()
            .expect("test context should carry the exact run binding");
        let active = provider
            .stream(request.into(), context)
            .await
            .expect("provider turn should start");
        assert_eq!(
            provider
                .interrupt_run(&binding)
                .await
                .expect("interrupt should dispatch"),
            AiProviderRunInterruptOutcome::RequestedSettled
        );
        assert_eq!(
            provider
                .close_run(&binding, AiProviderRunCloseReason::Cancelled)
                .await
                .expect("close should dispatch"),
            AiProviderRunCloseOutcome::Closed
        );
        drop(active);
        assert_eq!(counters.interrupts.load(Ordering::SeqCst), 1);
        assert_eq!(counters.shutdowns.load(Ordering::SeqCst), 1);
        assert_eq!(counters.kills.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn registration_swap_and_concurrent_turn_fail_closed() {
        let counters = Arc::new(Counters::new());
        counters.pending.store(true, Ordering::SeqCst);
        let pool = pool(counters, 2, 4);
        let binding = binding();
        let active = pool
            .start_fresh_turn(binding, registration("1.0.0"), turn())
            .await
            .expect("first turn should start");
        assert!(matches!(
            pool.start_fresh_turn(binding, registration("1.0.0"), turn())
                .await,
            Err(ProviderError::Rejected)
        ));
        drop(active);
        assert!(matches!(
            pool.start_fresh_turn(binding, registration("2.0.0"), turn())
                .await,
            Err(ProviderError::Rejected)
        ));
    }

    #[tokio::test]
    async fn stream_failure_invalidates_process_before_retry() {
        let counters = Arc::new(Counters::new());
        counters.stream_error.store(true, Ordering::SeqCst);
        let pool = pool(counters.clone(), 2, 4);
        let binding = binding();
        let registration = reasoning_registration("1.0.0", false);
        let events = pool
            .start_fresh_turn(
                binding,
                registration.clone(),
                turn_with_effort(ModelReasoningEffort::XHigh),
            )
            .await
            .expect("turn should start")
            .collect::<Vec<_>>()
            .await;
        assert!(matches!(events.as_slice(), [Err(ProviderError::Rejected)]));
        assert_eq!(counters.shutdowns.load(Ordering::SeqCst), 1);

        counters.stream_error.store(false, Ordering::SeqCst);
        pool.start_fresh_turn(
            binding,
            registration,
            turn_with_effort(ModelReasoningEffort::XHigh),
        )
        .await
        .expect("retry should use a replacement process")
        .collect::<Vec<_>>()
        .await;
        assert_eq!(counters.launches.load(Ordering::SeqCst), 2);
        assert_eq!(
            counters
                .reasoning_efforts
                .lock()
                .expect("reasoning-effort fixture should not be poisoned")
                .as_slice(),
            &[ModelReasoningEffort::XHigh, ModelReasoningEffort::XHigh]
        );
    }

    #[tokio::test]
    async fn capacity_and_turn_limits_apply_without_extra_launches() {
        let counters = Arc::new(Counters::new());
        let pool = pool(counters.clone(), 1, 1);
        let first = binding();
        pool.start_fresh_turn(first, registration("1.0.0"), turn())
            .await
            .expect("first turn should start")
            .collect::<Vec<_>>()
            .await;
        assert!(matches!(
            pool.start_fresh_turn(first, registration("1.0.0"), turn())
                .await,
            Err(ProviderError::RateLimited)
        ));
        let second = binding();
        assert!(matches!(
            pool.start_fresh_turn(second, registration("1.0.0"), turn())
                .await,
            Err(ProviderError::RateLimited)
        ));
        assert_eq!(counters.launches.load(Ordering::SeqCst), 1);

        pool.close_run(&first, AiProviderRunCloseReason::Completed)
            .await
            .expect("closing the admitted run should succeed");
        pool.start_fresh_turn(second, registration("2.0.0"), turn())
            .await
            .expect("rejected admission must not freeze a registration identity")
            .collect::<Vec<_>>()
            .await;
        assert_eq!(counters.launches.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn per_owner_admission_prevents_one_subject_from_exhausting_the_pool() {
        let counters = Arc::new(Counters::new());
        let limits = AiCodexAppServerRunLimits::new(
            3,
            2,
            Duration::from_secs(1),
            Duration::from_secs(1),
            Duration::from_secs(1),
            Duration::from_secs(1),
        )
        .expect("test limits should validate")
        .with_maximum_processes_per_owner(1)
        .expect("per-owner limit should validate");
        let pool = AiCodexAppServerRunPool::new(
            Arc::new(FakeFactory {
                counters: counters.clone(),
            }),
            limits,
        );
        pool.start_fresh_turn(binding_for_owner(1), registration("1.0.0"), turn())
            .await
            .expect("first owner turn should start")
            .collect::<Vec<_>>()
            .await;
        assert!(matches!(
            pool.start_fresh_turn(binding_for_owner(1), registration("1.0.0"), turn())
                .await,
            Err(ProviderError::RateLimited)
        ));
        pool.start_fresh_turn(binding_for_owner(2), registration("1.0.0"), turn())
            .await
            .expect("another owner should retain independent capacity")
            .collect::<Vec<_>>()
            .await;
        assert_eq!(counters.launches.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn interrupt_and_close_are_exact_and_idempotent() {
        let counters = Arc::new(Counters::new());
        counters.pending.store(true, Ordering::SeqCst);
        let pool = pool(counters.clone(), 1, 2);
        let binding = binding();
        let active = pool
            .start_fresh_turn(binding, registration("1.0.0"), turn())
            .await
            .expect("turn should start");
        assert_eq!(
            pool.interrupt_run(&binding)
                .await
                .expect("interrupt should succeed"),
            AiProviderRunInterruptOutcome::RequestedSettled
        );
        assert_eq!(counters.interrupts.load(Ordering::SeqCst), 1);
        assert_eq!(
            pool.close_run(&binding, AiProviderRunCloseReason::Cancelled)
                .await
                .expect("close should succeed"),
            AiProviderRunCloseOutcome::Closed
        );
        assert_eq!(
            pool.close_run(&binding, AiProviderRunCloseReason::Cancelled)
                .await
                .expect("duplicate close should be inert"),
            AiProviderRunCloseOutcome::NotActive
        );
        assert_eq!(counters.shutdowns.load(Ordering::SeqCst), 1);
        drop(active);
        assert_eq!(counters.kills.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn final_pool_drop_synchronously_invokes_process_tree_kill() {
        let counters = Arc::new(Counters::new());
        let pool = pool(counters.clone(), 1, 2);
        let binding = binding();
        pool.start_fresh_turn(binding, registration("1.0.0"), turn())
            .await
            .expect("turn should start")
            .collect::<Vec<_>>()
            .await;
        assert_eq!(counters.kills.load(Ordering::SeqCst), 0);
        drop(pool);
        assert_eq!(counters.kills.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn protocol_encoder_has_no_generic_or_experimental_method() {
        let mut guard =
            AiCodexAppServerProtocolActor::new(16 * 1024).expect("test guard should validate");
        let initialize = String::from_utf8(
            guard
                .initialize("test_client", "Test Client", "1.0.0")
                .expect("initialize should encode"),
        )
        .expect("frame should be UTF-8");
        guard
            .accept(br#"{"id":1,"result":{"userAgent":"test"}}"#)
            .expect("initialize response should bind");
        let thread = String::from_utf8(
            guard
                .start_fresh_thread(&turn())
                .expect("thread should encode"),
        )
        .expect("frame should be UTF-8");
        guard
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
            .expect("thread response should bind the exact thread");
        guard
            .accept(&thread_started_notification("thread-1"))
            .expect("thread notification should bind the exact thread");
        let turn = String::from_utf8(
            guard
                .start_turn("thread-1", &turn())
                .expect("turn should encode"),
        )
        .expect("frame should be UTF-8");
        assert!(initialize.contains("\"method\":\"initialize\""));
        assert!(!initialize.contains("experimentalApi"));
        assert!(initialize.contains("\"optOutNotificationMethods\""));
        assert!(thread.contains("\"ephemeral\":true"));
        assert!(thread.contains("\"developerInstructions\":\"trusted\""));
        assert!(thread.contains("\"approvalPolicy\":\"never\""));
        assert!(thread.contains("\"sandbox\":\"read-only\""));
        assert!(!thread.contains("dynamicTools"));
        assert!(!turn.contains("trusted"));
        assert!(!turn.contains("\"model\""));
        assert!(turn.contains("\"summary\":\"none\""));
    }

    #[test]
    fn protocol_initialization_uses_only_the_closed_notification_opt_out_profile() {
        let expected_opt_outs = json!([
            "thread/status/changed",
            "thread/readState/changed",
            "thread/settings/updated",
            "thread/goal/cleared",
            "mcpServer/startupStatus/updated",
            "account/rateLimits/updated",
            "account/updated",
            "turn/moderationMetadata",
        ]);

        let mut text_actor =
            AiCodexAppServerProtocolActor::new(64 * 1024).expect("actor should validate");
        let text: Value = serde_json::from_slice(
            &text_actor
                .initialize("test_client", "Test Client", "1.0.0")
                .expect("stable initialization should encode"),
        )
        .expect("stable initialization should be JSON");
        assert_eq!(
            text,
            json!({
                "id": 1,
                "method": "initialize",
                "params": {
                    "clientInfo": {
                        "name": "test_client",
                        "title": "Test Client",
                        "version": "1.0.0",
                    },
                    "capabilities": {
                        "optOutNotificationMethods": expected_opt_outs,
                    },
                },
            })
        );

        let mut dynamic_actor =
            AiCodexAppServerProtocolActor::new(64 * 1024).expect("actor should validate");
        let dynamic: Value = serde_json::from_slice(
            &dynamic_actor
                .initialize_with_dynamic_tools("test_client", "Test Client", "1.0.0")
                .expect("dynamic initialization should encode"),
        )
        .expect("dynamic initialization should be JSON");
        assert_eq!(
            dynamic,
            json!({
                "id": 1,
                "method": "initialize",
                "params": {
                    "clientInfo": {
                        "name": "test_client",
                        "title": "Test Client",
                        "version": "1.0.0",
                    },
                    "capabilities": {
                        "experimentalApi": true,
                        "optOutNotificationMethods": expected_opt_outs,
                    },
                },
            })
        );
    }

    #[test]
    fn protocol_admits_only_disabled_remote_control_status_during_initialization() {
        let mut before_initialize =
            AiCodexAppServerProtocolActor::new(64 * 1024).expect("test guard should validate");
        assert!(matches!(
            before_initialize.accept(&remote_control_status("disabled")),
            Err(ProviderError::Rejected)
        ));

        let mut actor = initialized_protocol_actor();
        assert!(matches!(
            actor.accept(&remote_control_status("disabled")),
            Ok(AiCodexAppServerInbound::RemoteControlDisabled)
        ));
        let thread = String::from_utf8(
            actor
                .start_fresh_thread(&turn())
                .expect("locked-down thread start should encode"),
        )
        .expect("thread request should be UTF-8");
        assert!(thread.contains("\"approvalPolicy\":\"never\""));
        assert!(thread.contains("\"sandbox\":\"read-only\""));
        assert!(matches!(
            actor.accept(&remote_control_status("disabled")),
            Err(ProviderError::Rejected)
        ));

        let mut read_after_start_request = initialized_protocol_actor();
        read_after_start_request
            .start_fresh_thread(&turn())
            .expect("thread start should encode");
        assert!(matches!(
            read_after_start_request.accept(&remote_control_status("disabled")),
            Ok(AiCodexAppServerInbound::RemoteControlDisabled)
        ));
        read_after_start_request
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
            .expect("thread response should bind");
        assert!(matches!(
            read_after_start_request.accept(&remote_control_status("disabled")),
            Err(ProviderError::Rejected)
        ));

        let cursor =
            crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
                .expect("retained cursor should validate");
        let mut read_after_resume_request = initialized_protocol_actor();
        read_after_resume_request
            .resume_thread(&cursor, &turn())
            .expect("thread resume should encode");
        assert!(matches!(
            read_after_resume_request.accept(&remote_control_status("disabled")),
            Ok(AiCodexAppServerInbound::RemoteControlDisabled)
        ));
        read_after_resume_request
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
            .expect("resume response should bind");
    }

    #[test]
    fn protocol_rejects_non_disabled_or_malformed_remote_control_status() {
        for status in [
            "connecting",
            "connected",
            "errored",
            "enabled",
            "error",
            "unknown",
        ] {
            let mut actor = initialized_protocol_actor();
            assert!(matches!(
                actor.accept(&remote_control_status(status)),
                Err(ProviderError::Rejected)
            ));
        }

        let invalid_values = [
            json!({
                "method": REMOTE_CONTROL_STATUS_CHANGED,
                "params": {
                    "status": "disabled",
                    "serverName": "development",
                    "installationId": "installation-1",
                    "environmentId": "remote-environment",
                },
                "emittedAtMs": 1,
            }),
            json!({
                "method": REMOTE_CONTROL_STATUS_CHANGED,
                "params": {
                    "status": "disabled",
                    "serverName": "development",
                    "installationId": "installation-1",
                    "environmentId": null,
                    "enabled": false,
                },
                "emittedAtMs": 1,
            }),
            json!({
                "method": REMOTE_CONTROL_STATUS_CHANGED,
                "params": {
                    "status": "disabled",
                    "serverName": "development",
                    "installationId": "installation-1",
                    "environmentId": null,
                },
                "emittedAtMs": 1,
                "remoteControl": false,
            }),
            json!({
                "method": REMOTE_CONTROL_STATUS_CHANGED,
                "params": {
                    "status": "disabled",
                    "serverName": "not a bounded identifier",
                    "installationId": "installation-1",
                    "environmentId": null,
                },
                "emittedAtMs": 1,
            }),
            json!({
                "method": REMOTE_CONTROL_STATUS_CHANGED,
                "params": {
                    "status": "disabled",
                    "serverName": "development",
                    "installationId": "x".repeat(MAXIMUM_IDENTIFIER_BYTES + 1),
                    "environmentId": null,
                },
                "emittedAtMs": 1,
            }),
            json!({
                "method": REMOTE_CONTROL_STATUS_CHANGED,
                "params": {
                    "status": "disabled",
                    "serverName": "development",
                    "installationId": "installation-1",
                    "environmentId": null,
                },
                "emittedAtMs": 0,
            }),
            json!({
                "method": REMOTE_CONTROL_STATUS_CHANGED,
                "params": {
                    "status": "disabled",
                    "serverName": "development",
                    "installationId": "installation-1",
                },
                "emittedAtMs": 1,
            }),
        ];
        for invalid in invalid_values {
            let mut actor = initialized_protocol_actor();
            let frame = serde_json::to_vec(&invalid).expect("invalid fixture should encode");
            assert!(matches!(actor.accept(&frame), Err(ProviderError::Rejected)));
        }
    }

    #[test]
    fn protocol_admits_bounded_startup_runtime_warnings_without_completing_thread_start() {
        for response_first in [true, false] {
            let mut actor = initialized_protocol_actor();
            actor.start_fresh_thread(&turn()).unwrap();
            let warning =
                runtime_warning_without_timestamp(None, "Optional capability is disabled.");
            let inbound = actor
                .accept(&warning)
                .expect("sole start RPC correlates an unthreaded warning");
            assert_eq!(
                format!("{inbound:?}"),
                "AiCodexAppServerInbound::RuntimeWarning"
            );
            assert_eq!(
                actor.thread_lifecycle_phase,
                ThreadLifecyclePhase::AwaitingResponseAndStarted
            );
            assert!(actor.active_thread_id.is_none());
            assert!(matches!(
                actor.accept(&runtime_warning_notification(Some("thread-1"), "bounded")),
                Ok(AiCodexAppServerInbound::RuntimeWarning)
            ));
            assert!(actor.active_thread_id.is_none());

            let response = br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#;
            let started = thread_started_notification("thread-1");
            if response_first {
                actor.accept(response).unwrap();
            } else {
                actor.accept(&started).unwrap();
            }
            assert!(matches!(
                actor.accept(&runtime_warning_notification(Some("thread-1"), "bounded")),
                Ok(AiCodexAppServerInbound::RuntimeWarning)
            ));
            assert!(matches!(
                actor.accept(&runtime_warning_notification(
                    Some("other-thread"),
                    "bounded"
                )),
                Err(ProviderError::Rejected)
            ));
            if response_first {
                actor.accept(&started).unwrap();
            } else {
                actor.accept(response).unwrap();
            }
            assert_eq!(actor.thread_lifecycle_phase, ThreadLifecyclePhase::Complete);
            assert!(matches!(
                actor.accept(&warning),
                Err(ProviderError::Rejected)
            ));
        }
    }

    #[test]
    fn protocol_binds_threaded_startup_warnings_only_to_the_exact_lifecycle() {
        for response_first in [true, false] {
            let mut actor = initialized_protocol_actor();
            actor.start_fresh_thread(&turn()).unwrap();
            let warning = runtime_warning_without_timestamp(Some("thread-1"), "bounded");
            actor.accept(&warning).unwrap();
            assert!(actor.active_thread_id.is_none());
            assert_eq!(actor.pending.len(), 1);
            assert_eq!(
                actor.thread_lifecycle_phase,
                ThreadLifecyclePhase::AwaitingResponseAndStarted
            );
            assert!(matches!(
                actor.accept(&runtime_warning_notification(
                    Some("other-thread"),
                    "bounded"
                )),
                Err(ProviderError::Rejected)
            ));
            actor.accept(&warning).unwrap();
            let response = br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#;
            let started = thread_started_notification("thread-1");
            if response_first {
                actor.accept(response).unwrap();
                assert_eq!(
                    actor.thread_lifecycle_phase,
                    ThreadLifecyclePhase::AwaitingStarted
                );
                actor.accept(&started).unwrap();
            } else {
                actor.accept(&started).unwrap();
                assert_eq!(
                    actor.thread_lifecycle_phase,
                    ThreadLifecyclePhase::AwaitingResponse
                );
                actor.accept(response).unwrap();
            }
            assert_eq!(actor.thread_lifecycle_phase, ThreadLifecyclePhase::Complete);
            assert!(actor.pending_start_warning_thread_id.is_none());
            assert!(matches!(
                actor.accept(&warning),
                Err(ProviderError::Rejected)
            ));
        }
    }

    #[test]
    fn protocol_rejects_startup_warning_targets_mismatching_either_first_binding() {
        for response_first in [true, false] {
            let mut actor = initialized_protocol_actor();
            actor.start_fresh_thread(&turn()).unwrap();
            actor
                .accept(&runtime_warning_notification(Some("thread-1"), "bounded"))
                .unwrap();
            let binding = if response_first {
                br#"{"id":2,"result":{"thread":{"id":"other-thread"}}}"#.to_vec()
            } else {
                thread_started_notification("other-thread")
            };
            assert!(matches!(
                actor.accept(&binding),
                Err(ProviderError::Rejected)
            ));
            assert!(actor.active_thread_id.is_none());
            assert_ne!(actor.thread_lifecycle_phase, ThreadLifecyclePhase::Complete);
        }
        for target in ["", " ", "bad\nthread", "bad\u{0}thread"] {
            let mut actor = initialized_protocol_actor();
            actor.start_fresh_thread(&turn()).unwrap();
            assert!(matches!(
                actor.accept(&runtime_warning_notification(Some(target), "bounded")),
                Err(ProviderError::Rejected)
            ));
            assert!(actor.pending_start_warning_thread_id.is_none());
        }
    }

    #[test]
    fn protocol_rejects_out_of_window_or_flooding_startup_runtime_warnings() {
        let warning = runtime_warning_without_timestamp(None, "bounded");
        let mut unbound = initialized_protocol_actor();
        assert!(matches!(
            unbound.accept(&warning),
            Err(ProviderError::Rejected)
        ));
        unbound.start_fresh_thread(&turn()).unwrap();
        for _ in 0..MAXIMUM_RUNTIME_WARNINGS_PER_WINDOW {
            assert!(matches!(
                unbound.accept(&warning),
                Ok(AiCodexAppServerInbound::RuntimeWarning)
            ));
        }
        assert!(matches!(
            unbound.accept(&warning),
            Err(ProviderError::Rejected)
        ));
        assert_eq!(
            unbound.thread_lifecycle_phase,
            ThreadLifecyclePhase::AwaitingResponseAndStarted
        );
    }

    #[test]
    fn protocol_admits_only_content_free_runtime_warnings_during_a_correlated_turn() {
        let mut actor = initialized_protocol_actor();
        actor
            .start_fresh_thread(&turn())
            .expect("thread start should encode");
        actor
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
            .expect("thread response should bind");
        actor
            .accept(&thread_started_notification("thread-1"))
            .expect("thread notification should bind");

        let warning = runtime_warning_notification(
            Some("thread-1"),
            "Code Mode is unavailable and remains disabled.",
        );
        assert!(matches!(
            actor.accept(&warning),
            Err(ProviderError::Rejected)
        ));
        assert!(matches!(
            actor.accept(&runtime_warning_without_timestamp(
                Some("thread-1"),
                "Still outside the warning admission window."
            )),
            Err(ProviderError::Rejected)
        ));

        actor
            .start_turn("thread-1", &turn())
            .expect("turn should begin the warning admission window");
        let inbound = actor
            .accept(&warning)
            .expect("correlated pending-turn warning should be admitted");
        assert!(matches!(inbound, AiCodexAppServerInbound::RuntimeWarning));
        assert_eq!(
            format!("{inbound:?}"),
            "AiCodexAppServerInbound::RuntimeWarning"
        );
        assert!(!format!("{inbound:?}").contains("Code Mode"));
        assert!(matches!(
            actor.accept(&runtime_warning_notification(None, "Still unavailable.")),
            Ok(AiCodexAppServerInbound::RuntimeWarning)
        ));
        assert!(matches!(
            actor.accept(&runtime_warning_without_timestamp(
                Some("thread-1"),
                "Timestamp metadata is optional for this warning."
            )),
            Ok(AiCodexAppServerInbound::RuntimeWarning)
        ));
        assert!(matches!(
            actor.accept(&lifecycle_notification(
                RUNTIME_WARNING,
                json!({"threadId": null, "message": "Still safely unavailable."}),
            )),
            Ok(AiCodexAppServerInbound::RuntimeWarning)
        ));

        actor
            .accept(br#"{"id":3,"result":{"turn":{"id":"turn-1"}}}"#)
            .expect("turn response should bind");
        actor
            .accept(&turn_started_notification("thread-1", "turn-1"))
            .expect("turn notification should bind");
        assert!(matches!(
            actor.accept(&runtime_warning_notification(
                Some("thread-1"),
                "Warning while the correlated turn is active.",
            )),
            Ok(AiCodexAppServerInbound::RuntimeWarning)
        ));
        actor
            .accept(&turn_completed_notification("thread-1", "turn-1"))
            .expect("turn should complete");
        assert!(matches!(
            actor.accept(&warning),
            Err(ProviderError::Rejected)
        ));

        actor
            .start_turn("thread-1", &turn())
            .expect("a later turn should have an independent warning budget");
        assert!(matches!(
            actor.accept(&warning),
            Ok(AiCodexAppServerInbound::RuntimeWarning)
        ));
    }

    #[test]
    fn protocol_rejects_malformed_mismatched_late_or_flooding_runtime_warnings() {
        let malformed = [
            br#"{"emittedAtMs":null,"method":"warning","params":{"message":"bounded"}}"#.as_slice(),
            br#"{"emittedAtMs":0,"method":"warning","params":{"message":"bounded"}}"#,
            br#"{"emittedAtMs":-1,"method":"warning","params":{"message":"bounded"}}"#,
            br#"{"emittedAtMs":9223372036854775808,"method":"warning","params":{"message":"bounded"}}"#,
            br#"{"emittedAtMs":"1","method":"warning","params":{"message":"bounded"}}"#,
            br#"{"emittedAtMs":1,"emittedAtMs":2,"method":"warning","params":{"message":"bounded"}}"#,
            br#"{"emittedAtMs":1,"method":"warning","params":{"message":"bounded"},"extra":true}"#,
            br#"{"emittedAtMs":1,"method":"warning","params":{}}"#,
            br#"{"emittedAtMs":1,"method":"warning","params":{"message":"bounded","extra":true}}"#,
            br#"{"emittedAtMs":1,"method":"warning","params":{"message":"bounded","threadId":7}}"#,
        ];
        for frame in malformed {
            let mut actor = active_protocol_actor();
            assert!(matches!(actor.accept(frame), Err(ProviderError::Rejected)));
        }

        for message in ["", "   ", "contains\ncontrol", "contains\u{7f}control"] {
            let mut actor = active_protocol_actor();
            assert!(matches!(
                actor.accept(&runtime_warning_notification(Some("thread-1"), message)),
                Err(ProviderError::Rejected)
            ));
        }
        let mut oversized = active_protocol_actor();
        assert!(matches!(
            oversized.accept(&runtime_warning_notification(
                Some("thread-1"),
                &"x".repeat(MAXIMUM_RUNTIME_WARNING_MESSAGE_BYTES + 1),
            )),
            Err(ProviderError::Rejected)
        ));
        let mut mismatched = active_protocol_actor();
        assert!(matches!(
            mismatched.accept(&runtime_warning_notification(
                Some("thread-other"),
                "bounded",
            )),
            Err(ProviderError::Rejected)
        ));
        assert!(matches!(
            mismatched.accept(&runtime_warning_without_timestamp(
                Some("thread-other"),
                "bounded",
            )),
            Err(ProviderError::Rejected)
        ));

        let mut count_limited = active_protocol_actor();
        for _ in 0..MAXIMUM_RUNTIME_WARNINGS_PER_WINDOW {
            assert!(matches!(
                count_limited.accept(&runtime_warning_notification(None, "bounded")),
                Ok(AiCodexAppServerInbound::RuntimeWarning)
            ));
        }
        assert!(matches!(
            count_limited.accept(&runtime_warning_notification(None, "one too many")),
            Err(ProviderError::Rejected)
        ));

        let mut byte_limited = active_protocol_actor();
        let maximum_message = "x".repeat(MAXIMUM_RUNTIME_WARNING_MESSAGE_BYTES);
        for _ in
            0..(MAXIMUM_RUNTIME_WARNING_BYTES_PER_WINDOW / MAXIMUM_RUNTIME_WARNING_MESSAGE_BYTES)
        {
            assert!(matches!(
                byte_limited.accept(&runtime_warning_notification(None, &maximum_message)),
                Ok(AiCodexAppServerInbound::RuntimeWarning)
            ));
        }
        assert!(matches!(
            byte_limited.accept(&runtime_warning_notification(None, "overflow")),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn protocol_accepts_schema_optional_outer_notification_timestamps() {
        let mut actor = initialized_protocol_actor();
        actor
            .start_fresh_thread(&turn())
            .expect("thread start should encode");
        actor
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
            .expect("thread response should bind");
        actor
            .accept(&lifecycle_notification_without_timestamp(
                "thread/started",
                json!({"thread": {"id": "thread-1"}}),
            ))
            .expect("thread notification should not require an outer timestamp");
        actor
            .start_turn("thread-1", &turn())
            .expect("turn should encode");
        actor
            .accept(br#"{"id":3,"result":{"turn":{"id":"turn-1"}}}"#)
            .expect("turn response should bind");
        actor
            .accept(&lifecycle_notification_without_timestamp(
                "turn/started",
                json!({
                    "threadId": "thread-1",
                    "turn": {"id": "turn-1", "items": [], "status": "inProgress"},
                }),
            ))
            .expect("turn notification should not require an outer timestamp");
        actor
            .accept(&lifecycle_notification_without_timestamp(
                "item/started",
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "startedAtMs": 1,
                    "item": {"id": "item-1", "type": "agentMessage", "text": ""},
                }),
            ))
            .expect("item start should not require an outer timestamp");
        actor
            .accept(&lifecycle_notification_without_timestamp(
                "item/agentMessage/delta",
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "itemId": "item-1",
                    "delta": "hello",
                }),
            ))
            .expect("message delta should not require an outer timestamp");
        actor
            .accept(&lifecycle_notification_without_timestamp(
                THREAD_TOKEN_USAGE_UPDATED,
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "tokenUsage": {
                        "last": {
                            "cacheWriteInputTokens": 0,
                            "cachedInputTokens": 0,
                            "inputTokens": 1,
                            "outputTokens": 1,
                            "reasoningOutputTokens": 0,
                            "totalTokens": 2,
                        },
                        "total": {
                            "cacheWriteInputTokens": 0,
                            "cachedInputTokens": 0,
                            "inputTokens": 1,
                            "outputTokens": 1,
                            "reasoningOutputTokens": 0,
                            "totalTokens": 2,
                        },
                        "modelContextWindow": 128000,
                    },
                }),
            ))
            .expect("usage should not require an outer timestamp");
        actor
            .accept(&lifecycle_notification_without_timestamp(
                "item/completed",
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "completedAtMs": 2,
                    "item": {"id": "item-1", "type": "agentMessage", "text": "hello"},
                }),
            ))
            .expect("item completion should not require an outer timestamp");
        actor
            .accept(&lifecycle_notification_without_timestamp(
                "turn/completed",
                json!({
                    "threadId": "thread-1",
                    "turn": {"id": "turn-1", "items": [], "status": "completed"},
                }),
            ))
            .expect("turn completion should not require an outer timestamp");
    }

    #[test]
    fn protocol_rejects_invalid_present_outer_notification_timestamps() {
        let malformed = [
            br#"{"emittedAtMs":null,"method":"item/started","params":{"threadId":"thread-1","turnId":"turn-1","startedAtMs":1,"item":{"id":"item-1","type":"agentMessage","text":""}}}"#.as_slice(),
            br#"{"emittedAtMs":0,"method":"item/started","params":{"threadId":"thread-1","turnId":"turn-1","startedAtMs":1,"item":{"id":"item-1","type":"agentMessage","text":""}}}"#,
            br#"{"emittedAtMs":-1,"method":"item/started","params":{"threadId":"thread-1","turnId":"turn-1","startedAtMs":1,"item":{"id":"item-1","type":"agentMessage","text":""}}}"#,
            br#"{"emittedAtMs":9223372036854775808,"method":"item/started","params":{"threadId":"thread-1","turnId":"turn-1","startedAtMs":1,"item":{"id":"item-1","type":"agentMessage","text":""}}}"#,
            br#"{"emittedAtMs":"1","method":"item/started","params":{"threadId":"thread-1","turnId":"turn-1","startedAtMs":1,"item":{"id":"item-1","type":"agentMessage","text":""}}}"#,
            br#"{"emittedAtMs":1,"emittedAtMs":2,"method":"item/started","params":{"threadId":"thread-1","turnId":"turn-1","startedAtMs":1,"item":{"id":"item-1","type":"agentMessage","text":""}}}"#,
            br#"{"emittedAtMs":1,"method":"item/started","params":{"threadId":"thread-1","turnId":"turn-1","startedAtMs":1,"item":{"id":"item-1","type":"agentMessage","text":""}},"extra":true}"#,
        ];
        for frame in malformed {
            let mut actor = active_protocol_actor();
            assert!(matches!(actor.accept(frame), Err(ProviderError::Rejected)));
        }

        let invalid_inner_timestamps = [
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "item": {"id": "item-1", "type": "agentMessage", "text": ""},
            }),
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "startedAtMs": null,
                "item": {"id": "item-1", "type": "agentMessage", "text": ""},
            }),
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "startedAtMs": 0,
                "item": {"id": "item-1", "type": "agentMessage", "text": ""},
            }),
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "startedAtMs": -1,
                "item": {"id": "item-1", "type": "agentMessage", "text": ""},
            }),
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "startedAtMs": "1",
                "item": {"id": "item-1", "type": "agentMessage", "text": ""},
            }),
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "startedAtMs": 9223372036854775808_u64,
                "item": {"id": "item-1", "type": "agentMessage", "text": ""},
            }),
        ];
        for params in invalid_inner_timestamps {
            let mut actor = active_protocol_actor();
            assert!(matches!(
                actor.accept(&lifecycle_notification_without_timestamp(
                    "item/started",
                    params,
                )),
                Err(ProviderError::Rejected)
            ));
        }

        let mut forbidden = active_protocol_actor();
        assert!(matches!(
            forbidden.accept(&lifecycle_notification_without_timestamp(
                "turn/steer",
                json!({}),
            )),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn protocol_admits_only_content_free_reasoning_item_lifecycle() {
        let mut actor = active_protocol_actor();
        let started = actor
            .accept(&reasoning_lifecycle_notification(
                "item/started",
                "reasoning-1",
                json!([]),
                json!([]),
            ))
            .expect("empty reasoning start should be admitted");
        assert_eq!(
            started,
            AiCodexAppServerInbound::ReasoningLifecycle { completed: false }
        );
        assert_eq!(
            format!("{started:?}"),
            "AiCodexAppServerInbound::ReasoningLifecycle { completed: false }"
        );
        let completed = actor
            .accept(&reasoning_lifecycle_notification(
                "item/completed",
                "reasoning-1",
                json!([]),
                json!([]),
            ))
            .expect("empty reasoning completion should be admitted");
        assert_eq!(
            completed,
            AiCodexAppServerInbound::ReasoningLifecycle { completed: true }
        );

        for (content, summary) in [
            (json!(["hidden reasoning"]), json!([])),
            (json!([]), json!(["unrequested summary"])),
            (json!({}), json!([])),
            (json!([]), json!({})),
        ] {
            let mut actor = active_protocol_actor();
            assert!(matches!(
                actor.accept(&reasoning_lifecycle_notification(
                    "item/started",
                    "reasoning-1",
                    content,
                    summary,
                )),
                Err(ProviderError::Rejected)
            ));
        }

        let mut actor = active_protocol_actor();
        assert!(matches!(
            actor.accept(&lifecycle_notification(
                "item/started",
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "startedAtMs": 1,
                    "item": {
                        "id": "reasoning-1",
                        "type": "reasoning",
                        "content": [],
                        "summary": [],
                        "extra": true,
                    },
                }),
            )),
            Err(ProviderError::Rejected)
        ));
    }

    fn reasoning_with_item_timing(
        method: &str,
        item_id: &str,
        started_at_ms: Option<Value>,
        completed_at_ms: Option<Value>,
    ) -> Vec<u8> {
        let mut frame: Value = serde_json::from_slice(&reasoning_lifecycle_notification(
            method,
            item_id,
            json!([]),
            json!([]),
        ))
        .expect("reasoning fixture should be JSON");
        let item = frame
            .pointer_mut("/params/item")
            .and_then(Value::as_object_mut)
            .expect("reasoning fixture should carry an item");
        if let Some(value) = started_at_ms {
            item.insert("startedAtMs".to_owned(), value);
        }
        if let Some(value) = completed_at_ms {
            item.insert("completedAtMs".to_owned(), value);
        }
        serde_json::to_vec(&frame).expect("reasoning fixture should encode")
    }

    #[test]
    fn protocol_admits_codex_0166_nested_reasoning_timing() {
        let mut actor = active_protocol_actor();
        // The exact 0.166.0 shapes: outer and nested timing, 53-byte item ID.
        let item_id = "rs_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        assert_eq!(item_id.len(), 53);
        let started = serde_json::to_vec(&json!({
            "method": "item/started",
            "params": {
                "threadId": "thread-1",
                "turnId": "turn-1",
                "startedAtMs": 1_793_910_000_000_u64,
                "item": {
                    "id": item_id,
                    "type": "reasoning",
                    "content": [],
                    "summary": [],
                    "startedAtMs": 1_793_910_000_000_u64,
                    "completedAtMs": null,
                },
            },
        }))
        .expect("start fixture should encode");
        let completed = serde_json::to_vec(&json!({
            "method": "item/completed",
            "params": {
                "threadId": "thread-1",
                "turnId": "turn-1",
                "completedAtMs": 1_793_910_002_000_u64,
                "item": {
                    "id": item_id,
                    "type": "reasoning",
                    "content": [],
                    "summary": [],
                    "startedAtMs": 1_793_910_000_000_u64,
                    "completedAtMs": 1_793_910_002_000_u64,
                },
            },
        }))
        .expect("completion fixture should encode");
        assert_eq!(
            actor.accept(&started).expect("0.166.0 start should pass"),
            AiCodexAppServerInbound::ReasoningLifecycle { completed: false }
        );
        assert_eq!(
            actor
                .accept(&completed)
                .expect("0.166.0 completion should pass"),
            AiCodexAppServerInbound::ReasoningLifecycle { completed: true }
        );
        assert!(actor.started_item_timings.is_empty());
    }

    #[test]
    fn protocol_keeps_accepting_pre_0166_reasoning_without_nested_timing() {
        let mut actor = active_protocol_actor();
        actor
            .accept(&reasoning_with_item_timing(
                "item/started",
                "reasoning-1",
                None,
                None,
            ))
            .expect("four-key start should pass");
        actor
            .accept(&reasoning_with_item_timing(
                "item/completed",
                "reasoning-1",
                None,
                None,
            ))
            .expect("four-key completion should pass");
    }

    #[test]
    fn protocol_rejects_malformed_nested_reasoning_timing_on_start() {
        for (started_at, completed_at) in [
            (Some(json!(null)), Some(json!(null))),
            (Some(json!("1")), Some(json!(null))),
            (Some(json!(1.5)), Some(json!(null))),
            (Some(json!(true)), Some(json!(null))),
            (Some(json!({})), Some(json!(null))),
            (Some(json!(0)), Some(json!(null))),
            (Some(json!(-1)), Some(json!(null))),
            (Some(json!(MAXIMUM_ITEM_TIMING_MS + 1)), Some(json!(null))),
            (Some(json!(u64::MAX)), Some(json!(null))),
            // A start cannot already have a completion time.
            (Some(json!(1)), Some(json!(2))),
            (None, Some(json!(null))),
            (None, Some(json!(2))),
        ] {
            let mut actor = active_protocol_actor();
            assert!(
                matches!(
                    actor.accept(&reasoning_with_item_timing(
                        "item/started",
                        "reasoning-1",
                        started_at.clone(),
                        completed_at.clone(),
                    )),
                    Err(ProviderError::Rejected)
                ),
                "start timing should be rejected: {started_at:?} {completed_at:?}"
            );
        }
    }

    #[test]
    fn protocol_rejects_malformed_nested_reasoning_timing_on_completion() {
        for (started_at, completed_at) in [
            // Completion must carry both timestamps as positive integers.
            (Some(json!(100)), None),
            (Some(json!(100)), Some(json!(null))),
            (None, Some(json!(100))),
            (Some(json!(100)), Some(json!(0))),
            (Some(json!(100)), Some(json!(-1))),
            (Some(json!(100)), Some(json!("101"))),
            (Some(json!(100)), Some(json!(101.5))),
            (Some(json!(100)), Some(json!(MAXIMUM_ITEM_TIMING_MS + 1))),
            // A completion cannot precede the start it reports.
            (Some(json!(100)), Some(json!(99))),
            // The start time must match the one observed on item/started.
            (Some(json!(101)), Some(json!(200))),
        ] {
            let mut actor = active_protocol_actor();
            actor
                .accept(&reasoning_with_item_timing(
                    "item/started",
                    "reasoning-1",
                    Some(json!(100)),
                    Some(json!(null)),
                ))
                .expect("timed start should pass");
            assert!(
                matches!(
                    actor.accept(&reasoning_with_item_timing(
                        "item/completed",
                        "reasoning-1",
                        started_at.clone(),
                        completed_at.clone(),
                    )),
                    Err(ProviderError::Rejected)
                ),
                "completion timing should be rejected: {started_at:?} {completed_at:?}"
            );
        }

        // An untimed start cannot gain timing at completion.
        let mut actor = active_protocol_actor();
        actor
            .accept(&reasoning_with_item_timing(
                "item/started",
                "reasoning-1",
                None,
                None,
            ))
            .expect("untimed start should pass");
        assert!(matches!(
            actor.accept(&reasoning_with_item_timing(
                "item/completed",
                "reasoning-1",
                Some(json!(1)),
                Some(json!(2)),
            )),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn protocol_keeps_timed_reasoning_strict_on_everything_else() {
        let timed_params = |item: Value| {
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "startedAtMs": 1,
                "item": item,
            })
        };
        let timed_item = || {
            json!({
                "id": "reasoning-1",
                "type": "reasoning",
                "content": [],
                "summary": [],
                "startedAtMs": 1,
                "completedAtMs": null,
            })
        };

        for (key, value) in [
            ("extra", json!(true)),
            ("durationMs", json!(1)),
            ("content", json!(["hidden reasoning"])),
            ("summary", json!(["unrequested summary"])),
            ("id", json!("has spaces\n")),
        ] {
            let mut item = timed_item();
            item.as_object_mut()
                .expect("item should be an object")
                .insert(key.to_owned(), value);
            let mut actor = active_protocol_actor();
            assert!(
                matches!(
                    actor.accept(&lifecycle_notification("item/started", timed_params(item))),
                    Err(ProviderError::Rejected)
                ),
                "{key} should be rejected on a timed item"
            );
        }

        for (thread_id, turn_id) in [("thread-other", "turn-1"), ("thread-1", "turn-other")] {
            let mut actor = active_protocol_actor();
            assert!(matches!(
                actor.accept(&lifecycle_notification(
                    "item/started",
                    json!({
                        "threadId": thread_id,
                        "turnId": turn_id,
                        "startedAtMs": 1,
                        "item": timed_item(),
                    }),
                )),
                Err(ProviderError::Rejected)
            ));
        }

        // A duplicate start, a duplicate completion, and a completion without
        // a start all stay fatal when timing is present.
        let start = reasoning_with_item_timing(
            "item/started",
            "reasoning-1",
            Some(json!(1)),
            Some(json!(null)),
        );
        let complete = reasoning_with_item_timing(
            "item/completed",
            "reasoning-1",
            Some(json!(1)),
            Some(json!(2)),
        );
        let mut actor = active_protocol_actor();
        actor.accept(&start).expect("first start should pass");
        assert!(matches!(actor.accept(&start), Err(ProviderError::Rejected)));
        let mut actor = active_protocol_actor();
        actor.accept(&start).expect("start should pass");
        actor.accept(&complete).expect("completion should pass");
        assert!(matches!(
            actor.accept(&complete),
            Err(ProviderError::Rejected)
        ));
        let mut actor = active_protocol_actor();
        actor.accept(&start).expect("start should pass");
        actor.accept(&complete).expect("completion should pass");
        assert!(matches!(actor.accept(&start), Err(ProviderError::Rejected)));
        let mut actor = active_protocol_actor();
        assert!(matches!(
            actor.accept(&complete),
            Err(ProviderError::Rejected)
        ));

        // The shared lifecycle flood ceiling still applies to timed items.
        let mut actor = active_protocol_actor();
        for index in 0..MAXIMUM_TEXT_BLOCKS {
            actor
                .accept(&reasoning_with_item_timing(
                    "item/started",
                    &format!("reasoning-{index}"),
                    Some(json!(1)),
                    Some(json!(null)),
                ))
                .expect("starts below the ceiling should pass");
        }
        assert!(matches!(
            actor.accept(&reasoning_with_item_timing(
                "item/started",
                "reasoning-over",
                Some(json!(1)),
                Some(json!(null)),
            )),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn protocol_admits_codex_0166_nested_timing_on_dynamic_tool_items() {
        let definition = dynamic_tool();
        let start = |actor: &mut AiCodexAppServerProtocolActor| {
            let thread_id = start_bound_dynamic_thread(actor, std::slice::from_ref(&definition));
            let input = AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
                ModelRequest {
                    instructions: Vec::new(),
                    continuation_mode: ModelContinuationMode::ProviderRetained,
                    tools: vec![definition.clone()],
                    ..model_request()
                },
                &AiCodexAppServerBootstrapInstructions::disabled(),
            )
            .expect("retained dynamic input should validate");
            start_bound_dynamic_turn(actor, &thread_id, &input, "turn-timed", 3);
            thread_id
        };
        let lifecycle = |thread_id: &str, started_at: Value| {
            lifecycle_notification(
                "item/started",
                json!({
                    "threadId": thread_id,
                    "turnId": "turn-timed",
                    "startedAtMs": 5,
                    "item": {
                        "arguments": {"Limit": 3},
                        "contentItems": null,
                        "durationMs": null,
                        "id": "call-timed",
                        "namespace": null,
                        "status": "inProgress",
                        "success": null,
                        "tool": "inventory_count",
                        "type": "dynamicToolCall",
                        "startedAtMs": started_at,
                        "completedAtMs": null,
                    },
                }),
            )
        };

        let mut actor = initialized_protocol_actor();
        let thread_id = start(&mut actor);
        assert!(matches!(
            actor.accept(&lifecycle(&thread_id, json!(5))),
            Ok(AiCodexAppServerInbound::DynamicToolLifecycle {
                completed: false,
                ..
            })
        ));
        assert_eq!(actor.started_item_timings.get("call-timed"), Some(&5));

        for malformed in [json!(0), json!(-1), json!("5"), json!(1.5), Value::Null] {
            let mut actor = initialized_protocol_actor();
            let thread_id = start(&mut actor);
            assert!(matches!(
                actor.accept(&lifecycle(&thread_id, malformed)),
                Err(ProviderError::Rejected)
            ));
        }
    }

    #[test]
    fn validate_item_timing_documents_the_admitted_shapes() {
        let item = |value: Value| value.as_object().expect("item should be an object").clone();
        let empty = item(json!({}));
        assert_eq!(validate_item_timing("item/started", &empty).unwrap(), None);
        assert_eq!(
            validate_item_timing("item/completed", &empty).unwrap(),
            None
        );
        assert_eq!(
            validate_item_timing(
                "item/started",
                &item(json!({"startedAtMs": 5, "completedAtMs": null}))
            )
            .unwrap(),
            Some(5)
        );
        assert_eq!(
            validate_item_timing("item/started", &item(json!({"startedAtMs": 5}))).unwrap(),
            Some(5)
        );
        assert_eq!(
            validate_item_timing(
                "item/completed",
                &item(json!({"startedAtMs": 5, "completedAtMs": 5}))
            )
            .unwrap(),
            Some(5)
        );
        assert_eq!(
            validate_item_timing(
                "item/completed",
                &item(json!({
                    "startedAtMs": MAXIMUM_ITEM_TIMING_MS,
                    "completedAtMs": MAXIMUM_ITEM_TIMING_MS,
                }))
            )
            .unwrap(),
            Some(MAXIMUM_ITEM_TIMING_MS)
        );
    }

    #[test]
    fn protocol_admits_codex_0166_nested_timing_on_web_search_items() {
        let mut actor = active_web_search_protocol_actor(ModelWebSearchDomainPolicy::PublicWeb, 2);
        let frame = |method: &str, outer: &str, item: Value| {
            lifecycle_notification(
                method,
                json!({"threadId": "thread-1", "turnId": "turn-1", outer: 5, "item": item}),
            )
        };
        let start = json!({
            "id": "ws-1", "type": "webSearch", "query": "", "action": null, "results": null,
            "startedAtMs": 5, "completedAtMs": null,
        });
        actor
            .accept(&frame("item/started", "startedAtMs", start))
            .expect("0.166.0 web-search start should pass");
        let completed = |started_at: i64| {
            json!({
                "id": "ws-1", "type": "webSearch", "query": "rust", "action": null, "results": null,
                "startedAtMs": started_at, "completedAtMs": 7,
            })
        };
        actor
            .accept(&frame("item/completed", "completedAtMs", completed(5)))
            .expect("0.166.0 web-search completion should pass");
        assert!(actor.started_item_timings.is_empty());

        let mut actor = active_web_search_protocol_actor(ModelWebSearchDomainPolicy::PublicWeb, 2);
        actor
            .accept(&frame(
                "item/started",
                "startedAtMs",
                json!({
                    "id": "ws-1", "type": "webSearch", "query": "", "action": null,
                    "results": null, "startedAtMs": 5, "completedAtMs": null,
                }),
            ))
            .expect("0.166.0 web-search start should pass");
        assert!(matches!(
            actor.accept(&frame("item/completed", "completedAtMs", completed(6))),
            Err(ProviderError::Rejected)
        ));

        let mut actor = active_web_search_protocol_actor(ModelWebSearchDomainPolicy::PublicWeb, 2);
        assert!(matches!(
            actor.accept(&frame(
                "item/started",
                "startedAtMs",
                json!({
                    "id": "ws-1", "type": "webSearch", "query": "", "action": null,
                    "results": null, "startedAtMs": "5", "completedAtMs": null,
                }),
            )),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn native_sleep_admits_codex_0166_nested_timing_and_binds_completion() {
        let timed = |thread: &str, method: &str, started_at: Value, completed_at: Value| {
            let mut frame: Value =
                serde_json::from_slice(&sleep_notification(thread, method, json!(1000))).unwrap();
            frame["params"]["item"]["startedAtMs"] = started_at;
            frame["params"]["item"]["completedAtMs"] = completed_at;
            serde_json::to_vec(&frame).unwrap()
        };
        let (mut actor, thread) = actor_after_native_control_replies();
        actor
            .accept(&timed(&thread, "item/started", json!(5), Value::Null))
            .expect("0.166.0 sleep start should pass");
        actor
            .accept(&timed(&thread, "item/completed", json!(5), json!(6)))
            .expect("0.166.0 sleep completion should pass");
        assert!(actor.started_item_timings.is_empty());

        let (mut actor, thread) = actor_after_native_control_replies();
        actor
            .accept(&timed(&thread, "item/started", json!(5), Value::Null))
            .expect("0.166.0 sleep start should pass");
        assert!(
            actor
                .accept(&timed(&thread, "item/completed", json!(4), json!(6)))
                .is_err()
        );

        let (mut actor, thread) = actor_after_native_control_replies();
        assert!(
            actor
                .accept(&timed(&thread, "item/started", json!("5"), Value::Null))
                .is_err()
        );
    }

    #[test]
    fn nested_reasoning_timing_does_not_leak_across_turns() {
        let mut actor = active_protocol_actor();
        actor
            .accept(&reasoning_with_item_timing(
                "item/started",
                "reasoning-1",
                Some(json!(1)),
                Some(json!(null)),
            ))
            .expect("timed start should pass");
        assert_eq!(actor.started_item_timings.len(), 1);
        actor
            .accept(&lifecycle_notification(
                "turn/completed",
                json!({
                    "threadId": "thread-1",
                    "turn": {"id": "turn-1", "status": "completed", "items": [], "error": null},
                }),
            ))
            .expect("turn completion should pass");
        assert!(actor.started_item_timings.is_empty());
    }

    #[test]
    fn native_web_search_thread_config_is_request_driven_and_allow_domain_aware() {
        let domains = ModelWebSearchDomainPolicy::allowed_domains(vec!["example.com".to_owned()])
            .expect("allow-domain policy should validate");
        let input = web_search_turn(domains, 2);
        let mut actor = initialized_protocol_actor();
        let frame = actor
            .start_fresh_thread(&input)
            .expect("enabled web-search thread should encode");
        let frame: Value = serde_json::from_slice(&frame).expect("thread frame should decode");
        assert_eq!(
            frame.pointer("/params/config/features.standalone_web_search"),
            Some(&Value::Bool(true))
        );
        assert_eq!(
            frame.pointer("/params/config/web_search"),
            Some(&json!("live"))
        );
        assert_eq!(
            frame.pointer("/params/config/tools.web_search.allowed_domains"),
            Some(&json!(["example.com"]))
        );
        assert_eq!(actor.thread_web_search_maximum_calls, Some(2));
        assert!(
            frame
                .pointer("/params/developerInstructions")
                .and_then(Value::as_str)
                .is_some_and(|instructions| instructions.contains("at most 2 calls"))
        );
        assert_eq!(
            frame.pointer("/params/config/features.shell_tool"),
            Some(&Value::Bool(false))
        );
        actor
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
            .expect("thread response should bind");
        actor
            .accept(&thread_started_notification("thread-1"))
            .expect("thread notification should bind");
        let changed_ceiling = web_search_turn(
            ModelWebSearchDomainPolicy::allowed_domains(vec!["example.com".to_owned()])
                .expect("allow-domain policy should validate"),
            3,
        );
        assert!(matches!(
            actor.start_turn("thread-1", &changed_ceiling),
            Err(ProviderError::InvalidRequest)
        ));
        actor
            .start_turn("thread-1", &input)
            .expect("the frozen ceiling should remain usable");

        let disabled = initialized_protocol_actor()
            .start_fresh_thread(&turn())
            .expect("disabled web-search thread should encode");
        let disabled: Value =
            serde_json::from_slice(&disabled).expect("disabled frame should decode");
        assert_eq!(
            disabled.pointer("/params/config/features.standalone_web_search"),
            Some(&Value::Bool(false))
        );
        assert_eq!(
            disabled.pointer("/params/config/web_search"),
            Some(&json!("disabled"))
        );

        assert!(matches!(
            AiCodexAppServerTurnInput::try_from_model_request(web_search_model_request(
                ModelWebSearchDomainPolicy::blocked_domains(vec!["example.com".to_owned()])
                    .expect("block-domain policy should validate"),
                2,
            )),
            Err(ProviderError::Unsupported)
        ));
    }

    #[test]
    fn fresh_actor_adopts_retained_web_search_state_but_bound_actor_rejects_changes() {
        let bootstrap = bootstrap_instructions();
        let domains = ModelWebSearchDomainPolicy::allowed_domains(vec!["example.com".to_owned()])
            .expect("allow-domain policy should validate");
        let request = ModelRequest {
            instructions: Vec::new(),
            continuation_mode: ModelContinuationMode::ProviderRetained,
            tools: vec![dynamic_tool()],
            builtin_tools: vec![ModelBuiltinTool::WebSearch {
                domains: domains.clone(),
            }],
            maximum_builtin_tool_calls: Some(2),
            ..model_request()
        };
        let input = AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
            request.clone(),
            &bootstrap,
        )
        .expect("retained web-search input should validate");
        let cursor = crate::AiProviderSessionCursor::new(
            "codex.app_server.thread.v2",
            "thread-retained-web-search",
        )
        .expect("retained cursor should validate");

        let mut fresh_actor = initialized_protocol_actor();
        let resume: Value = serde_json::from_slice(
            &fresh_actor
                .resume_thread(&cursor, &input)
                .expect("a fresh process actor should adopt the retained web-search state"),
        )
        .expect("resume frame should decode");
        assert_eq!(
            resume.pointer("/params/config/tools.web_search.allowed_domains"),
            Some(&json!(["example.com"]))
        );
        fresh_actor
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-web-search"}}}"#)
            .expect("resume response should bind");
        fresh_actor
            .accept(&thread_started_notification("thread-retained-web-search"))
            .expect("resume notification should bind");
        assert!(fresh_actor.retained_resume_ready(&cursor));
        fresh_actor
            .start_turn("thread-retained-web-search", &input)
            .expect("the adopted web-search state should admit the retained turn");

        let mut changed = request;
        changed.maximum_builtin_tool_calls = Some(3);
        let changed_input =
            AiCodexAppServerTurnInput::try_from_retained_dynamic_request(changed, &bootstrap)
                .expect("changed web-search input remains structurally valid");
        let mut bound_actor = initialized_protocol_actor();
        bound_actor
            .start_persistent_empty_thread_with_web_search(
                input.model(),
                input.reasoning_effort(),
                &bootstrap,
                input.tools(),
                input.web_search(),
            )
            .expect("retained web-search thread should encode");
        bound_actor
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-web-search"}}}"#)
            .expect("thread response should bind");
        bound_actor
            .accept(&thread_started_notification("thread-retained-web-search"))
            .expect("thread notification should bind");
        assert!(matches!(
            bound_actor.resume_thread(&cursor, &changed_input),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn native_web_search_lifecycle_surfaces_results_and_enforces_turn_ceiling() {
        let policy = ModelWebSearchDomainPolicy::allowed_domains(vec!["example.com".to_owned()])
            .expect("allow-domain policy should validate");
        let mut actor = active_web_search_protocol_actor(policy, 1);
        let started = actor
            .accept(&lifecycle_notification(
                "item/started",
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "startedAtMs": 1,
                    "item": {
                        "action": null,
                        "id": "search-1",
                        "query": "",
                        "results": null,
                        "type": "webSearch"
                    }
                }),
            ))
            .expect("web-search start should be admitted");
        assert!(matches!(
            started,
            AiCodexAppServerInbound::WebSearchLifecycle {
                ref call_id,
                completed: false,
                ..
            } if call_id == "search-1"
        ));
        let completed = actor
            .accept(&lifecycle_notification(
                "item/completed",
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "completedAtMs": 2,
                    "item": {
                        "action": {"queries": null, "query": "example.com", "type": "search"},
                        "id": "search-1",
                        "query": "example.com",
                        "results": [{
                            "domain": "www.example.com",
                            "ref_id": "turn0search0",
                            "snippet": "Example result",
                            "title": "Example Domain",
                            "type": "text_result",
                            "url": "https://www.example.com/"
                        }],
                        "type": "webSearch"
                    }
                }),
            ))
            .expect("web-search completion should be admitted");
        match completed {
            AiCodexAppServerInbound::WebSearchLifecycle {
                call_id,
                query,
                results,
                completed,
                ..
            } => {
                assert_eq!(call_id, "search-1");
                assert_eq!(query.as_deref(), Some("example.com"));
                assert!(completed);
                assert_eq!(results.len(), 1);
                assert_eq!(results[0].domain(), "www.example.com");
                assert_eq!(results[0].url(), "https://www.example.com/");
                assert_eq!(results[0].title(), "Example Domain");
                assert_eq!(results[0].snippet(), "Example result");
                assert_eq!(results[0].reference_id(), "turn0search0");
            }
            other => panic!("unexpected inbound: {other:?}"),
        }
        assert!(matches!(
            actor.accept(&lifecycle_notification(
                "item/started",
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "startedAtMs": 3,
                    "item": {
                        "action": null,
                        "id": "search-2",
                        "query": "",
                        "results": null,
                        "type": "webSearch"
                    }
                }),
            )),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn native_web_search_admits_empty_other_and_opaque_result_extensions() {
        let policy = ModelWebSearchDomainPolicy::allowed_domains(vec!["example.com".to_owned()])
            .expect("allow-domain policy should validate");
        let mut actor = active_web_search_protocol_actor(policy, 1);
        actor
            .accept(&lifecycle_notification(
                "item/started",
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "startedAtMs": 1,
                    "item": {"action": null, "id": "search-1", "query": "", "results": null, "type": "webSearch"}
                }),
            ))
            .expect("web-search start should be admitted");
        let completed = actor
            .accept(&lifecycle_notification(
                "item/completed",
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "completedAtMs": 2,
                    "item": {
                        "action": {"type": "other"},
                        "id": "search-1",
                        "query": "",
                        "results": [
                            {
                                "domain": "www.example.com",
                                "ref_id": "turn0search0",
                                "snippet": "Example result",
                                "thumbnail_url": "https://www.example.com/thumbnail.png",
                                "title": "Example Domain",
                                "type": "text_result",
                                "url": "https://www.example.com/"
                            },
                            {
                                "payload": {"future": true},
                                "type": "future_result"
                            },
                            true
                        ],
                        "type": "webSearch"
                    }
                }),
            ))
            .expect("schema-compatible opaque result extensions should be admitted");
        match completed {
            AiCodexAppServerInbound::WebSearchLifecycle {
                action,
                query,
                results,
                completed,
                ..
            } => {
                assert_eq!(action, Some(AiCodexAppServerWebSearchAction::Other));
                assert_eq!(query.as_deref(), Some(""));
                assert!(completed);
                assert_eq!(results.len(), 1);
                assert_eq!(results[0].domain(), "www.example.com");
            }
            other => panic!("unexpected inbound: {other:?}"),
        }
    }

    #[test]
    fn native_web_search_admits_completed_attempt_without_retrievable_page_metadata() {
        let policy = ModelWebSearchDomainPolicy::allowed_domains(vec!["example.com".to_owned()])
            .expect("allow-domain policy should validate");
        let mut actor = active_web_search_protocol_actor(policy, 1);
        actor
            .accept(&lifecycle_notification(
                "item/started",
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "startedAtMs": 1,
                    "item": {"action": null, "id": "search-1", "query": "", "results": null, "type": "webSearch"}
                }),
            ))
            .expect("web-search start should be admitted");
        let completed = actor
            .accept(&lifecycle_notification(
                "item/completed",
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "completedAtMs": 2,
                    "item": {
                        "action": {"type": "openPage", "url": "http://example.com/missing"},
                        "id": "search-1",
                        "query": "https://example.com/missing",
                        "results": [{
                            "ref_id": "turn0view0",
                            "snippet": "The requested page could not be retrieved.",
                            "title": "Unavailable page",
                            "type": "text_result"
                        }],
                        "type": "webSearch"
                    }
                }),
            ))
            .expect("a completed attempt with opaque partial metadata should be admitted");
        match completed {
            AiCodexAppServerInbound::WebSearchLifecycle {
                action,
                results,
                completed,
                ..
            } => {
                assert_eq!(
                    action,
                    Some(AiCodexAppServerWebSearchAction::OpenPage {
                        url: Some("http://example.com/missing".to_owned())
                    })
                );
                assert!(results.is_empty());
                assert!(completed);
            }
            other => panic!("unexpected inbound: {other:?}"),
        }
    }

    #[test]
    fn native_web_search_partial_results_still_enforce_present_domain_and_url_policy() {
        let policy = ModelWebSearchDomainPolicy::allowed_domains(vec!["example.com".to_owned()])
            .expect("allow-domain policy should validate");
        for result in [
            json!({
                "domain": "outside.test",
                "snippet": "No retrievable page.",
                "type": "text_result"
            }),
            json!({
                "snippet": "No retrievable page.",
                "type": "text_result",
                "url": "https://outside.test/missing"
            }),
        ] {
            assert!(matches!(
                parse_web_search_results(Some(&json!([result])), &policy),
                Err(ProviderError::Rejected)
            ));
        }
        assert!(matches!(
            parse_web_search_action(
                Some(&json!({"type": "openPage", "url": "ftp://example.com/file"})),
                "",
                &policy,
            ),
            Err(ProviderError::Rejected)
        ));
        assert_eq!(
            parse_web_search_results(
                Some(&json!([{
                    "domain": "example.com",
                    "ref_id": "turn0view0",
                    "snippet": "Observed over HTTP.",
                    "title": "Observed page",
                    "type": "text_result",
                    "url": "http://example.com/page"
                }])),
                &policy,
            )
            .expect("bounded in-policy HTTP metadata should remain opaque"),
            Vec::new()
        );
    }

    #[test]
    fn native_web_search_bounds_opaque_results_and_requires_search_terms() {
        let oversized = "x".repeat(MAXIMUM_WEB_SEARCH_RESULT_BYTES_PER_CALL);
        assert!(matches!(
            parse_web_search_results(
                Some(&json!([{"payload": oversized, "type": "future_result"}])),
                &ModelWebSearchDomainPolicy::PublicWeb,
            ),
            Err(ProviderError::Rejected)
        ));
        assert!(matches!(
            parse_web_search_action(
                Some(&json!({"query": "", "queries": [], "type": "search"})),
                "",
                &ModelWebSearchDomainPolicy::PublicWeb,
            ),
            Err(ProviderError::Rejected)
        ));
        assert!(matches!(
            parse_web_search_action(
                Some(&json!({"queries": ["example.com"], "type": "search"})),
                "",
                &ModelWebSearchDomainPolicy::PublicWeb,
            ),
            Ok(Some(AiCodexAppServerWebSearchAction::Search { .. }))
        ));
    }

    #[test]
    fn native_web_search_rejects_results_outside_the_active_allow_domains() {
        let policy = ModelWebSearchDomainPolicy::allowed_domains(vec!["example.com".to_owned()])
            .expect("allow-domain policy should validate");
        let mut actor = active_web_search_protocol_actor(policy, 1);
        actor
            .accept(&lifecycle_notification(
                "item/started",
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "startedAtMs": 1,
                    "item": {"action": null, "id": "search-1", "query": "", "results": null, "type": "webSearch"}
                }),
            ))
            .expect("web-search start should be admitted");
        assert!(matches!(
            actor.accept(&lifecycle_notification(
                "item/completed",
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "completedAtMs": 2,
                    "item": {
                        "action": {"query": "outside", "type": "search"},
                        "id": "search-1",
                        "query": "outside",
                        "results": [{
                            "domain": "outside.test",
                            "ref_id": "turn0search0",
                            "snippet": "Outside result",
                            "title": "Outside",
                            "type": "text_result",
                            "url": "https://outside.test/"
                        }],
                        "type": "webSearch"
                    }
                }),
            )),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn protocol_admits_one_content_free_retained_usage_snapshot_without_recharging_it() {
        let cursor =
            crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
                .expect("cursor should validate");
        let mut actor = initialized_protocol_actor();
        actor
            .resume_thread(&cursor, &turn())
            .expect("resume should begin a retained lifecycle");
        actor
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
            .expect("resume response should bind");
        let snapshot = token_usage_notification("thread-retained-1", "turn-previous");
        let inbound = actor
            .accept(&snapshot)
            .expect("one retained cumulative snapshot should be admitted");
        assert_eq!(
            inbound,
            AiCodexAppServerInbound::RetainedResumeUsageSnapshot
        );
        assert_eq!(
            format!("{inbound:?}"),
            "AiCodexAppServerInbound::RetainedResumeUsageSnapshot"
        );
        assert!(matches!(
            actor.accept(&snapshot),
            Err(ProviderError::Rejected)
        ));
        assert_eq!(actor.thread_lifecycle_phase, ThreadLifecyclePhase::Complete);
        actor
            .accept(&thread_started_notification("thread-retained-1"))
            .expect("a provider that also emits thread started remains supported");
        assert!(matches!(
            actor.accept(&thread_started_notification("thread-retained-1")),
            Err(ProviderError::Rejected)
        ));
        actor
            .start_turn("thread-retained-1", &turn())
            .expect("the new turn should start");
        actor
            .accept(br#"{"id":3,"result":{"turn":{"id":"turn-current"}}}"#)
            .expect("turn response should bind");
        actor
            .accept(&turn_started_notification(
                "thread-retained-1",
                "turn-current",
            ))
            .expect("turn notification should bind");
        assert!(matches!(
            actor.accept(&token_usage_notification(
                "thread-retained-1",
                "turn-current",
            )),
            Ok(AiCodexAppServerInbound::Notification { ref method, .. })
                if method == THREAD_TOKEN_USAGE_UPDATED
        ));

        let mut notification_first = initialized_protocol_actor();
        notification_first
            .resume_thread(&cursor, &turn())
            .expect("resume should begin");
        assert!(matches!(
            notification_first.accept(&snapshot),
            Ok(AiCodexAppServerInbound::RetainedResumeUsageSnapshot)
        ));
        notification_first
            .accept(&thread_started_notification("thread-retained-1"))
            .expect("thread notification should bind first");
        notification_first
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
            .expect("thread response should complete the lifecycle");

        let mut snapshot_first = initialized_protocol_actor();
        snapshot_first
            .resume_thread(&cursor, &turn())
            .expect("snapshot-first resume should begin");
        snapshot_first
            .accept(&snapshot)
            .expect("snapshot may precede the response");
        snapshot_first
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
            .expect("response should complete snapshot-first resume");
        snapshot_first
            .start_turn("thread-retained-1", &turn())
            .expect("snapshot-first resume should permit a bounded turn");

        let mut fallback_consumed = initialized_protocol_actor();
        fallback_consumed
            .resume_thread(&cursor, &turn())
            .expect("fallback fixture resume should begin");
        fallback_consumed
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
            .expect("resume response should bind");
        fallback_consumed
            .accept(&snapshot)
            .expect("usage snapshot should make a direct turn available");
        fallback_consumed
            .start_turn("thread-retained-1", &turn())
            .expect("turn start should consume the resume fallback");
        assert!(matches!(
            fallback_consumed.accept(&thread_started_notification("thread-retained-1")),
            Err(ProviderError::Rejected)
        ));

        let mut new_thread = initialized_protocol_actor();
        new_thread
            .start_persistent_empty_thread(
                "model-1",
                ModelReasoningEffort::Unspecified,
                &AiCodexAppServerBootstrapInstructions::disabled(),
                &[],
            )
            .expect("new persistent thread should start");
        new_thread
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-new"}}}"#)
            .expect("new thread response should bind");
        assert!(matches!(
            new_thread.accept(&token_usage_notification("thread-new", "turn-empty")),
            Err(ProviderError::Rejected)
        ));
        assert_eq!(
            new_thread.thread_lifecycle_phase,
            ThreadLifecyclePhase::AwaitingStarted
        );
        new_thread
            .accept(&thread_started_notification("thread-new"))
            .expect("usage cannot replace new-thread lifecycle evidence");

        let mut negative = initialized_protocol_actor();
        negative
            .resume_thread(&cursor, &turn())
            .expect("negative fixture resume should begin");
        let mut invalid_usage: Value = serde_json::from_slice(&token_usage_notification(
            "thread-retained-1",
            "turn-previous",
        ))
        .expect("usage fixture should decode");
        *invalid_usage
            .pointer_mut("/params/tokenUsage/last/inputTokens")
            .expect("input token field should exist") = json!(-1);
        assert!(matches!(
            negative
                .accept(&serde_json::to_vec(&invalid_usage).expect("invalid usage should encode")),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn protocol_admits_runtime_warning_after_strict_retained_resume() {
        let mut actor = initialized_protocol_actor();
        actor
            .start_persistent_empty_thread(
                "model-1",
                ModelReasoningEffort::Unspecified,
                &trusted_bootstrap(),
                &[],
            )
            .expect("persistent empty thread should encode");
        actor
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
            .expect("thread response should bind");
        actor
            .accept(&thread_started_notification("thread-retained-1"))
            .expect("thread notification should bind");
        actor
            .start_turn("thread-retained-1", &turn())
            .expect("newly bound first turn should start directly");
        actor
            .accept(br#"{"id":3,"result":{"turn":{"id":"turn-1"}}}"#)
            .expect("first turn response should bind");
        actor
            .accept(&turn_started_notification("thread-retained-1", "turn-1"))
            .expect("first turn notification should bind");
        actor
            .accept(&turn_completed_notification("thread-retained-1", "turn-1"))
            .expect("first turn should complete");

        let cursor =
            crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
                .expect("cursor should validate");
        actor
            .resume_thread(&cursor, &turn())
            .expect("later retained lifecycle should resume");
        actor
            .accept(br#"{"id":4,"result":{"thread":{"id":"thread-retained-1"}}}"#)
            .expect("resume response should bind");
        actor
            .accept(&thread_started_notification("thread-retained-1"))
            .expect("resume notification should bind");
        actor
            .start_turn("thread-retained-1", &turn())
            .expect("resumed turn should start");
        assert!(matches!(
            actor.accept(&runtime_warning_notification(
                Some("thread-retained-1"),
                "Code Mode remains unavailable after resume.",
            )),
            Ok(AiCodexAppServerInbound::RuntimeWarning)
        ));
    }

    #[test]
    fn protocol_deprecation_notice_is_bounded_content_free_and_resume_correlated() {
        let cursor =
            crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
                .unwrap();
        let resume = || {
            let mut actor = initialized_protocol_actor();
            actor.resume_thread(&cursor, &turn()).unwrap();
            actor
        };
        let notice = |params| lifecycle_notification(DEPRECATION_NOTICE, params);
        let frame = notice(
            json!({"summary":"Deprecated resume option", "details":"Use its replacement.\nNo action required."}),
        );
        for started_first in [false, true] {
            let mut actor = resume();
            if started_first {
                actor
                    .accept(&thread_started_notification("thread-retained-1"))
                    .unwrap();
            }
            let inbound = actor.accept(&frame).unwrap();
            assert!(matches!(inbound, AiCodexAppServerInbound::RuntimeWarning));
            assert_eq!(
                format!("{inbound:?}"),
                "AiCodexAppServerInbound::RuntimeWarning"
            );
            assert!(!actor.retained_resume_ready(&cursor));
            actor
                .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
                .unwrap();
            assert!(actor.accept(&frame).is_err());
            if !started_first {
                actor
                    .accept(&thread_started_notification("thread-retained-1"))
                    .unwrap();
            }
            assert!(actor.retained_resume_ready(&cursor));
        }
        assert!(initialized_protocol_actor().accept(&frame).is_err());
        let mut uninitialized = AiCodexAppServerProtocolActor::new(64 * 1024).unwrap();
        assert!(uninitialized.accept(&frame).is_err());
        let mut fresh = initialized_protocol_actor();
        fresh.start_fresh_thread(&turn()).unwrap();
        assert!(fresh.accept(&frame).is_err());
        fresh
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
            .unwrap();
        fresh
            .accept(&thread_started_notification("thread-1"))
            .unwrap();
        fresh.start_turn("thread-1", &turn()).unwrap();
        assert!(fresh.accept(&frame).is_err());

        for params in [
            json!({"summary":"valid"}),
            json!({"summary":"valid", "details":null}),
        ] {
            assert!(resume().accept(&notice(params)).is_ok());
        }
        for params in [
            json!({}),
            json!({"summary":null}),
            json!({"summary":" "}),
            json!({"summary":"bad\ntext"}),
            json!({"summary":"valid", "details":4}),
            json!({"summary":"valid", "details":"bad\u{0000}text"}),
            json!({"summary":"valid", "threadId":"thread-retained-1"}),
            json!({"summary":"valid", "details":"x".repeat(MAXIMUM_RUNTIME_WARNING_MESSAGE_BYTES)}),
        ] {
            assert!(resume().accept(&notice(params)).is_err());
        }
        let mut count = resume();
        count
            .accept(&runtime_warning_notification(None, "shared budget"))
            .unwrap();
        for _ in 1..MAXIMUM_RUNTIME_WARNINGS_PER_WINDOW {
            count.accept(&frame).unwrap();
        }
        assert!(count.accept(&frame).is_err());
        let mut bytes = resume();
        let large = notice(json!({"summary":"x".repeat(MAXIMUM_RUNTIME_WARNING_MESSAGE_BYTES)}));
        for _ in 0..MAXIMUM_RUNTIME_WARNING_BYTES_PER_WINDOW / MAXIMUM_RUNTIME_WARNING_MESSAGE_BYTES
        {
            bytes.accept(&large).unwrap();
        }
        assert!(bytes.accept(&frame).is_err());
    }

    #[test]
    fn protocol_admits_bounded_runtime_warning_in_every_exact_resume_interleaving() {
        let cursor =
            crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
                .expect("cursor should validate");
        let warning = runtime_warning_notification(
            Some("thread-retained-1"),
            "A bounded runtime feature remains unavailable.",
        );

        let mut warning_first = initialized_protocol_actor();
        warning_first
            .resume_thread(&cursor, &turn())
            .expect("warning-first resume should begin");
        assert!(matches!(
            warning_first.accept(&warning),
            Ok(AiCodexAppServerInbound::RuntimeWarning)
        ));
        assert!(!warning_first.retained_resume_ready(&cursor));
        warning_first
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
            .expect("response should remain required after warning");
        assert!(!warning_first.retained_resume_ready(&cursor));
        warning_first
            .accept(&thread_started_notification("thread-retained-1"))
            .expect("started notification should complete warning-first resume");
        assert!(warning_first.retained_resume_ready(&cursor));

        let mut response_first = initialized_protocol_actor();
        response_first
            .resume_thread(&cursor, &turn())
            .expect("response-first resume should begin");
        response_first
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
            .expect("response should bind");
        assert!(matches!(
            response_first.accept(&runtime_warning_without_timestamp(
                None,
                "The schema permits this warning timestamp to be absent.",
            )),
            Ok(AiCodexAppServerInbound::RuntimeWarning)
        ));
        assert!(!response_first.retained_resume_ready(&cursor));
        response_first
            .accept(&thread_started_notification("thread-retained-1"))
            .expect("started notification should remain required");
        assert!(response_first.retained_resume_ready(&cursor));

        let mut started_first = initialized_protocol_actor();
        started_first
            .resume_thread(&cursor, &turn())
            .expect("started-first resume should begin");
        started_first
            .accept(&thread_started_notification("thread-retained-1"))
            .expect("started notification should bind first");
        assert!(matches!(
            started_first.accept(&warning),
            Ok(AiCodexAppServerInbound::RuntimeWarning)
        ));
        assert!(!started_first.retained_resume_ready(&cursor));
        started_first
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
            .expect("response should remain required after warning");
        assert!(started_first.retained_resume_ready(&cursor));
    }

    #[test]
    fn protocol_keeps_warnings_closed_outside_correlated_start_resume_or_turn_windows() {
        let cursor =
            crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
                .expect("cursor should validate");
        let warning = runtime_warning_notification(
            Some("thread-retained-1"),
            "A bounded runtime feature remains unavailable.",
        );

        let mut mismatched = initialized_protocol_actor();
        mismatched
            .resume_thread(&cursor, &turn())
            .expect("mismatch fixture should begin resume");
        assert!(matches!(
            mismatched.accept(&runtime_warning_notification(
                Some("thread-other"),
                "A warning for another thread must not cross this window.",
            )),
            Err(ProviderError::Rejected)
        ));
        assert!(!mismatched.retained_resume_ready(&cursor));

        let mut idle = initialized_protocol_actor();
        assert!(matches!(
            idle.accept(&runtime_warning_notification(
                None,
                "No correlated thread operation."
            )),
            Err(ProviderError::Rejected)
        ));

        let mut new_thread = initialized_protocol_actor();
        new_thread
            .start_persistent_empty_thread(
                "model-1",
                ModelReasoningEffort::Unspecified,
                &trusted_bootstrap(),
                &[],
            )
            .expect("new-thread fixture should begin");
        assert!(matches!(
            new_thread.accept(&runtime_warning_notification(
                None,
                "A correlated startup warning."
            )),
            Ok(AiCodexAppServerInbound::RuntimeWarning)
        ));
        new_thread
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-new"}}}"#)
            .expect("start response remains required");
        new_thread
            .accept(&thread_started_notification("thread-new"))
            .expect("started notification remains required");
        assert!(matches!(
            new_thread.accept(&runtime_warning_notification(
                None,
                "Completed start is idle."
            )),
            Err(ProviderError::Rejected)
        ));

        let mut deleting = initialized_protocol_actor();
        deleting
            .resume_thread(&cursor, &turn())
            .expect("delete fixture resume should begin");
        deleting
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
            .expect("delete fixture response should bind");
        deleting
            .accept(&thread_started_notification("thread-retained-1"))
            .expect("delete fixture started should bind");
        deleting
            .delete_thread(&cursor)
            .expect("delete fixture should enter deletion window");
        assert!(matches!(
            deleting.accept(&warning),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn protocol_accepts_timestamped_thread_started_in_either_correlated_order() {
        let mut response_first = initialized_protocol_actor();
        response_first
            .start_fresh_thread(&turn())
            .expect("thread start should encode");
        response_first
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
            .expect("thread response should bind");
        let started = thread_started_notification("thread-1");
        assert!(matches!(
            response_first.accept(&started),
            Ok(AiCodexAppServerInbound::Notification { method, params })
                if method == "thread/started"
                    && params.pointer("/thread/id").and_then(Value::as_str) == Some("thread-1")
                    && params.get("emittedAtMs").is_none()
        ));
        assert!(matches!(
            response_first.accept(&started),
            Err(ProviderError::Rejected)
        ));

        let mut notification_first = initialized_protocol_actor();
        notification_first
            .start_fresh_thread(&turn())
            .expect("thread start should encode");
        notification_first
            .accept(&thread_started_notification("thread-2"))
            .expect("notification may precede its correlated response");
        notification_first
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-2"}}}"#)
            .expect("matching response should bind after the notification");

        let cursor =
            crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
                .expect("retained cursor should validate");
        let mut resumed = initialized_protocol_actor();
        resumed
            .resume_thread(&cursor, &turn())
            .expect("thread resume should encode");
        resumed
            .accept(&thread_started_notification("thread-retained-1"))
            .expect("resume notification may precede its response");
        resumed
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
            .expect("resume response should match the protected cursor");
    }

    #[test]
    fn retained_actor_repeats_response_first_create_resume_and_turn_lifecycle() {
        let mut actor = initialized_protocol_actor();
        actor
            .start_persistent_empty_thread(
                "model-1",
                ModelReasoningEffort::Unspecified,
                &trusted_bootstrap(),
                &[],
            )
            .expect("persistent create should encode");
        actor
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
            .expect("create response should bind");
        actor
            .accept(&thread_started_notification("thread-retained-1"))
            .expect("create notification should complete the lifecycle");

        let cursor =
            crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
                .expect("retained cursor should validate");
        actor
            .resume_thread(&cursor, &turn())
            .expect("the same actor should begin a new resume lifecycle");
        assert!(!actor.retained_resume_ready(&cursor));
        actor
            .accept(br#"{"id":3,"result":{"thread":{"id":"thread-retained-1"}}}"#)
            .expect("resume response should belong to the new lifecycle");
        assert!(!actor.retained_resume_ready(&cursor));
        actor
            .accept(&thread_started_notification("thread-retained-1"))
            .expect("resume notification should complete the new lifecycle");
        assert!(actor.retained_resume_ready(&cursor));
        actor
            .start_turn("thread-retained-1", &turn())
            .expect("turn should start only after both resume observations");
    }

    #[test]
    fn retained_actor_repeats_notification_first_create_and_resume_lifecycle() {
        let mut actor = initialized_protocol_actor();
        actor
            .start_persistent_empty_thread(
                "model-1",
                ModelReasoningEffort::Unspecified,
                &trusted_bootstrap(),
                &[],
            )
            .expect("persistent create should encode");
        actor
            .accept(&thread_started_notification("thread-retained-1"))
            .expect("create notification may arrive first");
        let cursor =
            crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
                .expect("retained cursor should validate");
        assert!(matches!(
            actor.resume_thread(&cursor, &turn()),
            Err(ProviderError::Rejected)
        ));
        actor
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
            .expect("create response should complete the lifecycle");

        actor
            .resume_thread(&cursor, &turn())
            .expect("resume should begin a fresh observation phase");
        assert!(!actor.retained_resume_ready(&cursor));
        actor
            .accept(&thread_started_notification("thread-retained-1"))
            .expect("resume notification may arrive first");
        assert!(!actor.retained_resume_ready(&cursor));
        actor
            .accept(br#"{"id":3,"result":{"thread":{"id":"thread-retained-1"}}}"#)
            .expect("resume response should complete the lifecycle");
        assert!(actor.retained_resume_ready(&cursor));
        actor
            .start_turn("thread-retained-1", &turn())
            .expect("turn should start after notification-first correlation");
    }

    #[test]
    fn retained_actor_completes_three_consecutive_turns_on_one_cursor() {
        let mut actor = initialized_protocol_actor();
        actor
            .start_persistent_empty_thread(
                "model-1",
                ModelReasoningEffort::Unspecified,
                &trusted_bootstrap(),
                &[],
            )
            .expect("persistent create should encode");
        actor
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
            .expect("create response should bind");
        actor
            .accept(&thread_started_notification("thread-retained-1"))
            .expect("create notification should complete the lifecycle");
        let cursor =
            crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
                .expect("retained cursor should validate");

        for cycle in 0_u64..3 {
            actor
                .resume_thread(&cursor, &turn())
                .expect("each terminal turn should admit another exact resume");
            assert!(!actor.retained_resume_ready(&cursor));
            let resume_id = 3 + cycle * 2;
            let resume_response = format!(
                r#"{{"id":{resume_id},"result":{{"thread":{{"id":"thread-retained-1"}}}}}}"#
            );
            if cycle % 2 == 0 {
                actor
                    .accept(resume_response.as_bytes())
                    .expect("response-first resume should bind");
                assert!(!actor.retained_resume_ready(&cursor));
                actor
                    .accept(&thread_started_notification("thread-retained-1"))
                    .expect("response-first notification should complete resume");
            } else {
                actor
                    .accept(&thread_started_notification("thread-retained-1"))
                    .expect("notification-first resume should bind");
                assert!(!actor.retained_resume_ready(&cursor));
                actor
                    .accept(resume_response.as_bytes())
                    .expect("notification-first response should complete resume");
            }
            assert!(actor.retained_resume_ready(&cursor));

            actor
                .start_turn("thread-retained-1", &turn())
                .expect("ready retained lifecycle should admit a turn");
            let turn_id = format!("turn-retained-{cycle}");
            let turn_response_id = resume_id + 1;
            let turn_response =
                format!(r#"{{"id":{turn_response_id},"result":{{"turn":{{"id":"{turn_id}"}}}}}}"#);
            actor
                .accept(turn_response.as_bytes())
                .expect("turn response should bind");
            actor
                .accept(&turn_started_notification("thread-retained-1", &turn_id))
                .expect("turn notification should bind");
            actor
                .accept(&turn_completed_notification("thread-retained-1", &turn_id))
                .expect("tool-free terminal turn should complete");
        }
    }

    #[test]
    fn retained_actor_requires_each_lifecycle_pair_and_preserves_dynamic_definitions() {
        let input = AiCodexAppServerTurnInput::try_from_dynamic_request(dynamic_model_request())
            .expect("dynamic input should validate");
        let mut actor = initialized_protocol_actor();
        actor
            .start_persistent_empty_thread(
                "model-1",
                ModelReasoningEffort::Unspecified,
                &AiCodexAppServerBootstrapInstructions::disabled(),
                input.tools(),
            )
            .expect("persistent dynamic create should encode");
        actor
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
            .expect("create response should bind");

        let cursor =
            crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
                .expect("retained cursor should validate");
        assert!(matches!(
            actor.resume_thread(&cursor, &input),
            Err(ProviderError::Rejected)
        ));
        actor
            .accept(&thread_started_notification("thread-retained-1"))
            .expect("missing create notification should complete the lifecycle");
        actor
            .resume_thread(&cursor, &input)
            .expect("complete create lifecycle should permit exact resume");
        actor
            .accept(br#"{"id":3,"result":{"thread":{"id":"thread-retained-1"}}}"#)
            .expect("resume response should bind");
        assert!(matches!(
            actor.resume_thread(&cursor, &input),
            Err(ProviderError::Rejected)
        ));
        actor
            .accept(&thread_started_notification("thread-retained-1"))
            .expect("resume notification should complete the lifecycle");

        actor
            .start_turn("thread-retained-1", &input)
            .expect("first retained turn should encode");
        actor
            .accept(br#"{"id":4,"result":{"turn":{"id":"turn-retained-1"}}}"#)
            .expect("turn response should bind");
        actor
            .accept(&turn_started_notification(
                "thread-retained-1",
                "turn-retained-1",
            ))
            .expect("turn notification should bind");
        actor
            .accept(&turn_completed_notification(
                "thread-retained-1",
                "turn-retained-1",
            ))
            .expect("tool-free terminal turn should complete");

        let mut changed_request = dynamic_model_request();
        changed_request.tools[0].description = "Changed after binding.".to_owned();
        let changed_input = AiCodexAppServerTurnInput::try_from_dynamic_request(changed_request)
            .expect("changed definition remains structurally valid");
        assert!(matches!(
            actor.resume_thread(&cursor, &changed_input),
            Err(ProviderError::Rejected)
        ));
        actor
            .resume_thread(&cursor, &input)
            .expect("second exact resume should begin after terminal turn");
        actor
            .accept(br#"{"id":5,"result":{"thread":{"id":"thread-retained-1"}}}"#)
            .expect("second resume response should bind");
        actor
            .accept(&thread_started_notification("thread-retained-1"))
            .expect("second resume notification should bind");
        assert!(matches!(
            actor.start_turn("thread-retained-1", &changed_input),
            Err(ProviderError::InvalidRequest)
        ));
        actor
            .start_turn("thread-retained-1", &input)
            .expect("frozen definitions should remain usable");
    }

    #[test]
    fn moderation_metadata_opt_out_still_fails_closed_if_the_peer_ignores_it() {
        let mut actor = active_protocol_actor();
        assert!(matches!(
            actor.accept(&lifecycle_notification(
                "turn/moderationMetadata",
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "metadata": {"generation": {}, "prompt": {}, "tool_call": {}, "tool_response": {}},
                }),
            )),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn account_status_opt_out_never_accepts_auth_control_or_hides_errors() {
        for auth_mode in [json!("chatgpt"), json!("apikey"), Value::Null] {
            let mut actor = initialized_protocol_actor();
            actor.start_fresh_thread(&turn()).unwrap();
            assert!(
                matches!(
                    actor.accept(&lifecycle_notification(
                        "account/updated",
                        json!({"authMode": auth_mode, "planType": null}),
                    )),
                    Err(ProviderError::Rejected)
                ),
                "a server ignoring the negotiated opt-out still fails closed"
            );
        }
        let mut actor = initialized_protocol_actor();
        actor.start_fresh_thread(&turn()).unwrap();
        assert!(matches!(
            actor.accept(
                br#"{"id":2,"error":{"code":401,"message":"synthetic authentication failure"}}"#
            ),
            Err(ProviderError::Rejected)
        ));
        let mut actor = initialized_protocol_actor();
        assert!(matches!(
            actor.accept(br#"{"id":40,"method":"account/chatgptAuthTokens/refresh","params":{}}"#),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn protocol_rejects_invalid_lifecycle_envelopes_and_thread_correlation() {
        let invalid_frames: [&[u8]; 6] = [
            br#"{"emittedAtMs":0,"method":"thread/started","params":{"thread":{"id":"thread-1"}}}"#,
            br#"{"emittedAtMs":-1,"method":"thread/started","params":{"thread":{"id":"thread-1"}}}"#,
            br#"{"emittedAtMs":9223372036854775808,"method":"thread/started","params":{"thread":{"id":"thread-1"}}}"#,
            br#"{"emittedAtMs":"1","method":"thread/started","params":{"thread":{"id":"thread-1"}}}"#,
            br#"{"emittedAtMs":1,"emittedAtMs":2,"method":"thread/started","params":{"thread":{"id":"thread-1"}}}"#,
            br#"{"emittedAtMs":1,"method":"thread/started","params":{"thread":{"id":"thread-1"}},"unexpected":true}"#,
        ];
        for frame in invalid_frames {
            let mut actor = initialized_protocol_actor();
            actor
                .start_fresh_thread(&turn())
                .expect("thread start should encode");
            assert!(matches!(actor.accept(frame), Err(ProviderError::Rejected)));
        }

        let mut unknown = initialized_protocol_actor();
        assert!(matches!(
            unknown.accept(&lifecycle_notification("thread/unknown", json!({}))),
            Err(ProviderError::Rejected)
        ));

        let mut response_first_mismatch = initialized_protocol_actor();
        response_first_mismatch
            .start_fresh_thread(&turn())
            .expect("thread start should encode");
        response_first_mismatch
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
            .expect("thread response should bind");
        assert!(matches!(
            response_first_mismatch.accept(&thread_started_notification("thread-other")),
            Err(ProviderError::Rejected)
        ));

        let mut notification_first_mismatch = initialized_protocol_actor();
        notification_first_mismatch
            .start_fresh_thread(&turn())
            .expect("thread start should encode");
        notification_first_mismatch
            .accept(&thread_started_notification("thread-other"))
            .expect("first notification binds its claimed thread");
        assert!(matches!(
            notification_first_mismatch
                .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#),
            Err(ProviderError::Rejected)
        ));

        let mut after_delete = initialized_protocol_actor();
        after_delete
            .start_fresh_thread(&turn())
            .expect("thread start should encode");
        after_delete
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
            .expect("thread response should bind");
        after_delete
            .accept(&thread_started_notification("thread-1"))
            .expect("thread notification should bind");
        let cursor = crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-1")
            .expect("cursor should validate");
        after_delete
            .delete_thread(&cursor)
            .expect("thread delete should encode");
        after_delete
            .accept(br#"{"id":3,"result":{}}"#)
            .expect("thread delete response should bind");
        assert!(matches!(
            after_delete.accept(&thread_started_notification("thread-1")),
            Err(ProviderError::Rejected)
        ));

        let mut malformed_delete = deleting_protocol_actor();
        assert!(matches!(
            malformed_delete.accept(br#"{"id":3,"result":{"deleted":true}}"#),
            Err(ProviderError::Rejected)
        ));

        for status in ["idle", "systemError", "active", "notLoaded", "unknown"] {
            let mut deleting = deleting_protocol_actor();
            let status = if status == "active" {
                json!({"type": status, "activeFlags": []})
            } else {
                json!({"type": status})
            };
            assert!(matches!(
                deleting.accept(&lifecycle_notification(
                    "thread/status/changed",
                    json!({"threadId": "thread-1", "status": status}),
                )),
                Err(ProviderError::Rejected)
            ));
        }
        let mut wrong_status_thread = deleting_protocol_actor();
        assert!(matches!(
            wrong_status_thread.accept(&thread_status_notification(
                "thread-other",
                json!({"type": "notLoaded"}),
            )),
            Err(ProviderError::Rejected)
        ));
        let mut extra_status_field = deleting_protocol_actor();
        assert!(matches!(
            extra_status_field.accept(&lifecycle_notification(
                "thread/status/changed",
                json!({
                    "threadId": "thread-1",
                    "status": {"type": "notLoaded", "activeFlags": []},
                }),
            )),
            Err(ProviderError::Rejected)
        ));

        let mut mcp = active_protocol_actor();
        assert!(matches!(
            mcp.accept(&lifecycle_notification(
                "mcpServer/startupStatus/updated",
                json!({
                    "threadId": "thread-1",
                    "name": "untrusted",
                    "status": "ready",
                    "error": null,
                    "failureReason": null,
                }),
            )),
            Err(ProviderError::Rejected)
        ));

        let mut account_limits = active_protocol_actor();
        assert!(matches!(
            account_limits.accept(&lifecycle_notification(
                "account/rateLimits/updated",
                json!({"rateLimits": {"primary": {"usedPercent": 1.0}}}),
            )),
            Err(ProviderError::Rejected)
        ));

        let mut thread_settings = active_protocol_actor();
        assert!(matches!(
            thread_settings.accept(&lifecycle_notification(
                "thread/settings/updated",
                json!({"threadId": "thread-1", "threadSettings": {"summary": "none"}}),
            )),
            Err(ProviderError::Rejected)
        ));

        let mut thread_goal = active_protocol_actor();
        assert!(matches!(
            thread_goal.accept(&lifecycle_notification(
                "thread/goal/cleared",
                json!({"threadId": "thread-1"}),
            )),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn protocol_rejects_every_forbidden_item_and_server_request() {
        let forbidden_items = [
            "commandExecution",
            "fileChange",
            "mcpToolCall",
            "dynamicToolCall",
            "collabToolCall",
            "webSearch",
            "imageView",
        ];
        for item_type in forbidden_items {
            let mut guard = active_protocol_actor();
            let frame = lifecycle_notification(
                "item/started",
                json!({
                    "item": {"type": item_type, "id": "item-1"},
                    "startedAtMs": 1,
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                }),
            );
            assert!(matches!(guard.accept(&frame), Err(ProviderError::Rejected)));
        }

        let mut guard =
            AiCodexAppServerProtocolActor::new(16 * 1024).expect("test guard should validate");
        let server_request = br#"{"id":7,"method":"item/tool/call","params":{}}"#;
        assert!(matches!(
            guard.accept(server_request),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn direct_dynamic_tool_turn_rejects_every_native_item_surface() {
        let input = AiCodexAppServerTurnInput::try_from_dynamic_request(dynamic_model_request())
            .expect("dynamic request should convert");
        for item_type in [
            "commandExecution",
            "fileChange",
            "mcpToolCall",
            "collabToolCall",
            "webSearch",
            "imageView",
        ] {
            for (method, timestamp) in [
                ("item/started", "startedAtMs"),
                ("item/completed", "completedAtMs"),
            ] {
                let mut actor = initialized_protocol_actor();
                let thread_id = start_bound_dynamic_thread(&mut actor, input.tools());
                start_bound_dynamic_turn(&mut actor, &thread_id, &input, "turn-native-1", 3);
                let mut params = json!({
                    "item": {"type": item_type, "id": "native-item-1"},
                    "threadId": thread_id,
                    "turnId": "turn-native-1",
                });
                params
                    .as_object_mut()
                    .expect("native item params should be an object")
                    .insert(timestamp.to_owned(), json!(1));
                let frame = lifecycle_notification(method, params);
                assert!(
                    matches!(actor.accept(&frame), Err(ProviderError::Rejected)),
                    "native item {item_type} at {method} must fail the direct dynamic-tool turn"
                );
            }
        }
    }

    #[test]
    fn protocol_accepts_only_correlated_responses_and_allowlisted_notifications() {
        let mut unbound =
            AiCodexAppServerProtocolActor::new(16 * 1024).expect("test guard should validate");
        let delta = lifecycle_notification(
            "item/agentMessage/delta",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "itemId": "item-1",
                "delta": "hello",
            }),
        );
        assert!(matches!(
            unbound.accept(&delta),
            Err(ProviderError::Rejected)
        ));

        let mut guard =
            AiCodexAppServerProtocolActor::new(16 * 1024).expect("test guard should validate");
        guard
            .initialize("test_client", "Test Client", "1.0.0")
            .expect("initialize should encode");
        let response = br#"{"id":1,"result":{"userAgent":"test"}}"#;
        assert!(matches!(
            guard.accept(response),
            Ok(AiCodexAppServerInbound::Response {
                method: "initialize",
                ..
            })
        ));
        assert!(matches!(
            guard.accept(response),
            Err(ProviderError::Rejected)
        ));

        guard
            .start_fresh_thread(&turn())
            .expect("thread request should encode");
        guard
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
            .expect("thread response should bind");
        guard
            .accept(&thread_started_notification("thread-1"))
            .expect("thread notification should bind");
        guard
            .start_turn("thread-1", &turn())
            .expect("turn request should encode");
        guard
            .accept(br#"{"id":3,"result":{"turn":{"id":"turn-1"}}}"#)
            .expect("turn response should bind");
        guard
            .accept(&turn_started_notification("thread-1", "turn-1"))
            .expect("turn notification should bind");
        guard
            .accept(&lifecycle_notification(
                "item/started",
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "startedAtMs": 1,
                    "item": {"id": "item-1", "type": "agentMessage", "text": ""},
                }),
            ))
            .expect("agent message lifecycle should bind");
        assert!(matches!(
            guard.accept(&delta),
            Ok(AiCodexAppServerInbound::Notification { .. })
        ));
        let unknown = lifecycle_notification("turn/steer", json!({}));
        assert!(matches!(
            guard.accept(&unknown),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn protocol_fences_timestamped_turn_item_usage_completion_and_interruption() {
        let mut actor = active_protocol_actor();
        assert!(matches!(
            actor.accept(&turn_started_notification("thread-1", "turn-1")),
            Err(ProviderError::Rejected)
        ));

        let item_started = lifecycle_notification(
            "item/started",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "startedAtMs": 1,
                "item": {"id": "item-1", "type": "agentMessage", "text": ""},
            }),
        );
        actor
            .accept(&item_started)
            .expect("first exact item lifecycle should be admitted");
        assert!(matches!(
            actor.accept(&item_started),
            Err(ProviderError::Rejected)
        ));

        actor
            .accept(&lifecycle_notification(
                "item/agentMessage/delta",
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "itemId": "item-1",
                    "delta": "hello",
                }),
            ))
            .expect("delta should bind to the active agent-message item");
        actor
            .accept(&lifecycle_notification(
                "thread/tokenUsage/updated",
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "tokenUsage": {
                        "last": {
                            "cachedInputTokens": 0,
                            "inputTokens": 1,
                            "outputTokens": 1,
                            "reasoningOutputTokens": 0,
                            "totalTokens": 2,
                        },
                        "total": {
                            "cachedInputTokens": 0,
                            "inputTokens": 1,
                            "outputTokens": 1,
                            "reasoningOutputTokens": 0,
                            "totalTokens": 2,
                        },
                    },
                }),
            ))
            .expect("usage should remain bound to the active turn");

        let item_completed = lifecycle_notification(
            "item/completed",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "completedAtMs": 2,
                "item": {"id": "item-1", "type": "agentMessage", "text": "hello"},
            }),
        );
        actor
            .accept(&item_completed)
            .expect("matching item completion should be admitted");
        assert!(matches!(
            actor.accept(&item_completed),
            Err(ProviderError::Rejected)
        ));

        actor
            .interrupt_turn("thread-1", "turn-1")
            .expect("exact turn interruption should encode");
        actor
            .accept(br#"{"id":4,"result":{}}"#)
            .expect("interruption response should correlate");
        let completed = lifecycle_notification(
            "turn/completed",
            json!({
                "threadId": "thread-1",
                "turn": {
                    "id": "turn-1",
                    "items": [],
                    "status": "interrupted",
                },
            }),
        );
        actor
            .accept(&completed)
            .expect("interrupted terminal turn should be admitted once");
        assert!(matches!(
            actor.accept(&completed),
            Err(ProviderError::Rejected)
        ));
        assert!(matches!(
            actor.accept(&lifecycle_notification(
                "item/agentMessage/delta",
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "itemId": "item-1",
                    "delta": "late",
                }),
            )),
            Err(ProviderError::Rejected)
        ));

        let mut mismatched = active_protocol_actor();
        assert!(matches!(
            mismatched.accept(&lifecycle_notification(
                "thread/tokenUsage/updated",
                json!({
                    "threadId": "thread-other",
                    "turnId": "turn-1",
                    "tokenUsage": {},
                }),
            )),
            Err(ProviderError::Rejected)
        ));
        assert!(matches!(
            mismatched.accept(&lifecycle_notification(
                "thread/tokenUsage/updated",
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-other",
                    "tokenUsage": {},
                }),
            )),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn protocol_reopens_only_completed_agent_message_identifiers_within_the_turn_bound() {
        let started = |timestamp: i64, item_type: &str| {
            lifecycle_notification(
                "item/started",
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "startedAtMs": timestamp,
                    "item": {"id": "message-reused", "type": item_type, "text": ""},
                }),
            )
        };
        let completed = |timestamp: i64| {
            lifecycle_notification(
                "item/completed",
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "completedAtMs": timestamp,
                    "item": {
                        "id": "message-reused",
                        "type": "agentMessage",
                        "text": "complete",
                    },
                }),
            )
        };

        let mut actor = active_protocol_actor();
        actor
            .accept(&started(1, "agentMessage"))
            .expect("first agent-message lifecycle should start");
        actor
            .accept(&completed(2))
            .expect("first agent-message lifecycle should complete");
        actor
            .accept(&started(3, "agentMessage"))
            .expect("a later agent-message segment may reuse the completed identifier");
        actor
            .accept(&lifecycle_notification(
                "item/agentMessage/delta",
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    "itemId": "message-reused",
                    "delta": "continued",
                }),
            ))
            .expect("the reopened identifier should bind subsequent text deltas");
        actor
            .accept(&completed(4))
            .expect("the reopened lifecycle should complete");
        assert!(matches!(
            actor.accept(&started(5, "userMessage")),
            Err(ProviderError::Rejected)
        ));

        let mut bounded = active_protocol_actor();
        for occurrence in 0..MAXIMUM_TEXT_BLOCKS {
            let started_at = i64::try_from(occurrence * 2 + 1).expect("test timestamp should fit");
            let completed_at = started_at + 1;
            bounded
                .accept(&started(started_at, "agentMessage"))
                .expect("bounded reused lifecycle should start");
            bounded
                .accept(&completed(completed_at))
                .expect("bounded reused lifecycle should complete");
        }
        assert!(matches!(
            bounded.accept(&started(10_000, "agentMessage")),
            Err(ProviderError::Rejected)
        ));
    }

    async fn reference_dispatch_fixture() -> (
        Arc<Counters>,
        Arc<AiCodexAppServerLaunchedProcess>,
        AiCodexAppServerProtocolActor,
        AiCodexAppServerTurnDispatch,
    ) {
        let counters = Arc::new(Counters::new());
        let process = Arc::new(
            FakeFactory {
                counters: counters.clone(),
            }
            .launch(registration("0.148.0"))
            .await
            .unwrap(),
        );
        let mut input = turn();
        input.input[0] = "unavailable-marker".to_owned();
        let mut actor = initialized_protocol_actor();
        actor.start_fresh_thread(&input).unwrap();
        actor
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
            .unwrap();
        actor
            .accept(&thread_started_notification("thread-1"))
            .unwrap();
        let dispatch = AiCodexAppServerTurnDispatch {
            input,
            resolved: Some(ResolvedTurnInput {
                deadline: std::time::Instant::now() + Duration::from_secs(30),
                replacements: vec![(0, "test resolved value".to_owned())],
            }),
            scope: None,
        };
        (counters, process, actor, dispatch)
    }

    struct CodexFlushProbe {
        bytes: Vec<u8>,
        process: Option<Arc<AiCodexAppServerLaunchedProcess>>,
    }

    impl AsyncWrite for CodexFlushProbe {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            bytes: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            self.bytes.extend_from_slice(bytes);
            std::task::Poll::Ready(Ok(bytes.len()))
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            assert!(self.bytes.ends_with(b"\n"));
            if let Some(process) = &self.process {
                process.force_kill();
                std::task::Poll::Ready(Ok(()))
            } else {
                std::task::Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into()))
            }
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn codex_unscoped_flush_failure_poisons_writer_and_retires_request_id() {
        let (_, _, mut actor, dispatch) = reference_dispatch_fixture().await;
        let marker = dispatch.turn_input().clone();
        let writer = AiCodexAppServerWriter::new(CodexFlushProbe {
            bytes: Vec::new(),
            process: None,
        });
        assert!(matches!(
            actor
                .write_turn("thread-1", marker.clone().into(), &writer)
                .await,
            Err(ProviderError::Rejected)
        ));
        let stale_id = {
            let state = writer.state.lock().await;
            assert!(state.poisoned);
            serde_json::from_slice::<Value>(&state.writer.bytes).unwrap()["id"].clone()
        };
        assert!(actor.pending.is_empty());
        assert!(actor.pending_turn_thread_id.is_none());
        assert!(matches!(
            actor
                .write_turn("thread-1", marker.clone().into(), &writer)
                .await,
            Err(ProviderError::Rejected)
        ));
        let retry = actor.start_turn("thread-1", &marker).unwrap();
        let retry_id = serde_json::from_slice::<Value>(&retry).unwrap()["id"]
            .as_u64()
            .unwrap();
        assert!(retry_id > stale_id.as_u64().unwrap());
        let stale = json!({"id": stale_id, "result": {"turn": {"id": "stale"}}});
        assert!(matches!(
            actor.accept(stale.to_string().as_bytes()),
            Err(ProviderError::Rejected)
        ));
    }

    #[tokio::test]
    async fn codex_kill_during_flush_poisons_writer_and_leaves_no_pending_turn() {
        let (counters, process, mut actor, dispatch) = reference_dispatch_fixture().await;
        let writer = AiCodexAppServerWriter::new(CodexFlushProbe {
            bytes: Vec::new(),
            process: Some(process.clone()),
        });
        let result = process
            .with_turn_dispatch(dispatch, |dispatch| async {
                actor.write_turn("thread-1", dispatch, &writer).await?;
                Ok(Box::pin(stream::empty()) as ProviderEventStream)
            })
            .await;
        assert!(matches!(result, Err(ProviderError::Rejected)));
        let state = writer.state.lock().await;
        assert!(state.poisoned);
        assert!(!state.writer.bytes.is_empty());
        assert_eq!(counters.kills.load(Ordering::SeqCst), 1);
        assert!(actor.pending.is_empty());
        assert!(actor.pending_turn_thread_id.is_none());
    }

    #[tokio::test]
    async fn codex_rechecks_scope_and_kill_before_resolved_and_marker_writes() {
        use tokio::io::AsyncReadExt;

        for expired in [false, true] {
            for kill in [false, true] {
                let (_, process, mut actor, mut dispatch) = reference_dispatch_fixture().await;
                let (active, ended) = oneshot::channel();
                dispatch.scope = Some(TurnWriteScope {
                    ended,
                    process: Arc::downgrade(&process),
                });
                if expired {
                    dispatch.resolved.as_mut().unwrap().deadline = std::time::Instant::now();
                }
                let launched = process.clone();
                BEFORE_CODEX_TURN_WRITE.set(Some(Box::new(move || {
                    if kill {
                        launched.force_kill();
                        Some(active)
                    } else {
                        drop(active);
                        None
                    }
                })));
                // Keep the scope open in the kill case so the kill check is exercised on its own.
                let (transport, mut reader) = tokio::io::duplex(4096);
                let writer = AiCodexAppServerWriter::new(transport);
                let marker = dispatch.turn_input().clone();
                let result = actor.write_turn("thread-1", dispatch, &writer).await;
                assert_eq!(actor.next_id, 4, "expired={expired}, kill={kill}");
                assert!(actor.pending.is_empty());
                assert!(actor.pending_turn_thread_id.is_none());
                assert!(matches!(result, Err(ProviderError::Rejected)));
                assert!(!writer.state.lock().await.poisoned);
                let mut byte = [0];
                assert!(
                    tokio::time::timeout(Duration::from_millis(10), reader.read_exact(&mut byte))
                        .await
                        .is_err()
                );
                actor.start_turn("thread-1", &marker).unwrap();
            }
        }
    }

    #[tokio::test]
    async fn codex_resolution_expires_while_waiting_for_the_writer_lock() {
        use tokio::io::AsyncReadExt;

        let (counters, process, mut actor, mut dispatch) = reference_dispatch_fixture().await;
        dispatch.resolved.as_mut().unwrap().deadline =
            std::time::Instant::now() + Duration::from_millis(30);
        let (transport, mut reader) = tokio::io::duplex(4096);
        let writer = AiCodexAppServerWriter::new(transport);
        let lock = writer.state.lock().await;
        let (result, ()) = tokio::join!(
            process.with_turn_dispatch(dispatch, |dispatch| async {
                actor.write_turn("thread-1", dispatch, &writer).await?;
                Ok(Box::pin(stream::empty()) as ProviderEventStream)
            }),
            async {
                tokio::time::sleep(Duration::from_millis(60)).await;
                drop(lock);
            },
        );
        drop(result.unwrap());
        let mut bytes = vec![0; 4096];
        let count = reader.read(&mut bytes).await.unwrap();
        let sent = std::str::from_utf8(&bytes[..count]).unwrap();
        assert!(sent.contains("unavailable-marker"));
        assert!(!sent.contains("test resolved value"));
        assert!(!writer.state.lock().await.poisoned);
        assert_eq!(counters.kills.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn abandoned_codex_write_poisons_and_kills_before_another_write() {
        use tokio::io::AsyncReadExt;

        let (counters, process, mut actor, dispatch) = reference_dispatch_fixture().await;
        let (transport, mut reader) = tokio::io::duplex(1);
        let writer = AiCodexAppServerWriter::new(transport);
        {
            let turn = process.with_turn_dispatch(dispatch, |dispatch| async {
                actor.write_turn("thread-1", dispatch, &writer).await?;
                Ok(Box::pin(stream::empty()) as ProviderEventStream)
            });
            let mut turn = std::pin::pin!(turn);
            let mut byte = [0];
            tokio::select! {
                biased;
                _ = &mut turn => panic!("the full resolved frame cannot fit in the pipe"),
                result = reader.read_exact(&mut byte) => assert_eq!(result.unwrap(), 1),
            }
        }
        assert_eq!(counters.kills.load(Ordering::SeqCst), 1);
        assert!(matches!(
            writer.write_frame(b"do not flush").await,
            Err(ProviderError::Rejected)
        ));
        process
            .shutdown(AiProviderRunCloseReason::ProtocolViolation)
            .await
            .unwrap();
        assert_eq!(counters.shutdowns.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn failed_codex_start_cannot_reuse_dispatch_but_can_encode_marker_clone() {
        let (counters, process, mut actor, dispatch) = reference_dispatch_fixture().await;
        let marker = dispatch.turn_input().clone();
        let mut saved = None;
        let result = process
            .with_turn_dispatch(dispatch, |dispatch| {
                saved = Some(dispatch);
                std::future::ready(Err(ProviderError::Rejected))
            })
            .await;
        assert!(matches!(result, Err(ProviderError::Rejected)));
        let writer = AiCodexAppServerWriter::new(tokio::io::sink());
        assert!(matches!(
            actor.write_turn("thread-1", saved.unwrap(), &writer).await,
            Err(ProviderError::Rejected)
        ));
        let frame = actor.start_turn("thread-1", &marker).unwrap();
        let encoded = std::str::from_utf8(&frame).unwrap();
        assert!(encoded.contains("unavailable-marker"));
        assert!(!encoded.contains("test resolved value"));
        assert_eq!(serde_json::from_slice::<Value>(&frame).unwrap()["id"], 3);
        assert!(!writer.state.lock().await.poisoned);
        assert_eq!(counters.kills.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn timed_out_codex_start_cannot_write_its_dispatch_later() {
        let (counters, process, mut actor, dispatch) = reference_dispatch_fixture().await;
        let mut saved = None;
        let result = tokio::time::timeout(
            Duration::from_millis(10),
            process.with_turn_dispatch(dispatch, |dispatch| {
                saved = Some(dispatch);
                std::future::pending()
            }),
        )
        .await;
        assert!(result.is_err());
        let writer = AiCodexAppServerWriter::new(tokio::io::sink());
        assert!(matches!(
            actor.write_turn("thread-1", saved.unwrap(), &writer).await,
            Err(ProviderError::Rejected)
        ));
        assert!(!writer.state.lock().await.poisoned);
        assert_eq!(counters.kills.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn codex_projects_control_responses_and_preserves_live_assistant_output() {
        let mut initializing = AiCodexAppServerProtocolActor::new(64 * 1024).unwrap();
        initializing.initialize("test", "Test", "1.0.0").unwrap();
        let initialized = initializing
            .accept(br#"{"id":1,"result":{"userAgent":"test","extra":"prompt echo"}}"#)
            .unwrap();
        assert!(
            matches!(initialized, AiCodexAppServerInbound::Response { result, .. }
            if result == json!({}))
        );

        let mut actor = active_protocol_actor();
        let started = lifecycle_notification(
            "item/started",
            json!({"threadId": "thread-1", "turnId": "turn-1", "startedAtMs": 1,
                "item": {"id": "assistant-1", "type": "agentMessage", "text": "",
                         "extra": "prompt echo"}, "extra": "prompt echo"}),
        );
        assert!(
            matches!(actor.accept(&started).unwrap(), AiCodexAppServerInbound::Notification { params, .. }
            if params == json!({"threadId": "thread-1", "turnId": "turn-1", "startedAtMs": 1,
                "item": {"id": "assistant-1", "type": "agentMessage", "text": ""}}))
        );
        let delta = lifecycle_notification(
            "item/agentMessage/delta",
            json!({"threadId": "thread-1", "turnId": "turn-1", "itemId": "assistant-1",
                "delta": "assistant answer", "extra": "prompt echo"}),
        );
        assert!(
            matches!(actor.accept(&delta).unwrap(), AiCodexAppServerInbound::Notification { params, .. }
            if params == json!({"threadId": "thread-1", "turnId": "turn-1", "itemId": "assistant-1",
                "delta": "assistant answer"}))
        );
    }

    #[test]
    fn user_message_lifecycle_projects_only_metadata() {
        let mut actor = active_protocol_actor();
        for (method, timestamp_key) in [
            ("item/started", "startedAtMs"),
            ("item/completed", "completedAtMs"),
        ] {
            let frame = lifecycle_notification(
                method,
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    (timestamp_key): 1,
                    "item": {"id": "user-1", "type": "userMessage",
                             "content": [{"type": "text", "text": "private reference data"}]},
                    "extra": "private reference data",
                }),
            );
            let inbound = actor.accept(&frame).unwrap();
            let AiCodexAppServerInbound::Notification { params, .. } = inbound else {
                panic!("expected a projected lifecycle notification");
            };
            assert_eq!(
                params,
                json!({
                    "threadId": "thread-1",
                    "turnId": "turn-1",
                    (timestamp_key): 1,
                    "item": {"id": "user-1", "type": "userMessage"},
                })
            );
        }
    }

    #[test]
    fn experimental_protocol_admits_only_an_exact_offered_dynamic_call_and_response() {
        let mut guard =
            AiCodexAppServerProtocolActor::new(64 * 1024).expect("test guard should validate");
        let initialize = String::from_utf8(
            guard
                .initialize_with_dynamic_tools("test_client", "Test Client", "1.0.0")
                .expect("experimental initialize should encode"),
        )
        .expect("frame should be UTF-8");
        assert!(initialize.contains("\"experimentalApi\":true"));
        guard
            .accept(br#"{"id":1,"result":{"userAgent":"test"}}"#)
            .expect("initialize response should bind");
        guard
            .initialized()
            .expect("initialized notification should encode");
        let input = AiCodexAppServerTurnInput::try_from_dynamic_request(dynamic_model_request())
            .expect("dynamic request should convert");
        let start = String::from_utf8(
            guard
                .start_dynamic_thread(&input)
                .expect("dynamic thread should encode"),
        )
        .expect("frame should be UTF-8");
        assert!(start.contains("\"dynamicTools\""));
        assert!(start.contains("\"inventory_count\""));
        assert!(start.contains("\"ephemeral\":true"));
        assert!(start.contains("\"approvalPolicy\":\"never\""));
        assert!(start.contains("\"sandbox\":\"read-only\""));
        let start_value: Value =
            serde_json::from_str(start.trim()).expect("dynamic start should remain valid JSON");
        for feature in DYNAMIC_TOOLS_ONLY_DISABLED_FEATURES {
            assert_eq!(
                start_value.pointer(&format!("/params/config/features.{feature}")),
                Some(&Value::Bool(false)),
                "thread config must disable native feature {feature}"
            );
        }
        assert_eq!(
            start_value.pointer("/params/environments"),
            Some(&json!([]))
        );
        assert_eq!(
            start_value.pointer("/params/config/features.shell_tool"),
            Some(&Value::Bool(false))
        );
        assert_eq!(
            start_value.pointer("/params/config/features.unified_exec"),
            Some(&Value::Bool(false))
        );
        assert_eq!(
            start_value.pointer("/params/config/features.code_mode"),
            Some(&Value::Bool(false))
        );
        assert_eq!(
            start_value.pointer("/params/config/features.code_mode_host"),
            Some(&Value::Bool(false))
        );
        assert_eq!(
            start_value.pointer("/params/config/features.code_mode_only"),
            Some(&Value::Bool(false))
        );
        assert_eq!(
            start_value.pointer("/params/config/features.apps"),
            Some(&Value::Bool(false))
        );
        assert_eq!(
            start_value.pointer("/params/config/features.browser_use"),
            Some(&Value::Bool(false))
        );
        assert_eq!(
            start_value.pointer("/params/config/features.computer_use"),
            Some(&Value::Bool(false))
        );
        assert_eq!(
            start_value.pointer("/params/config/tools.update_plan.enabled"),
            Some(&Value::Bool(false))
        );
        assert_eq!(
            start_value.pointer("/params/config/web_search"),
            Some(&Value::String("disabled".to_owned()))
        );
        guard
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
            .expect("thread response should bind");
        guard
            .accept(&thread_started_notification("thread-1"))
            .expect("thread notification should bind");
        let turn = String::from_utf8(
            guard
                .start_turn("thread-1", &input)
                .expect("turn request should encode"),
        )
        .expect("turn frame should be UTF-8");
        let turn_value: Value =
            serde_json::from_str(turn.trim()).expect("turn should remain valid JSON");
        assert_eq!(turn_value.pointer("/params/environments"), Some(&json!([])));
        guard
            .accept(br#"{"id":3,"result":{"turn":{"id":"turn-dynamic-1"}}}"#)
            .expect("turn response should bind");
        guard
            .accept(&turn_started_notification("thread-1", "turn-dynamic-1"))
            .expect("turn notification should bind");

        let started = lifecycle_notification(
            "item/started",
            json!({
                "item": {
                    "arguments": {"Limit": 3},
                    "id": "call-dynamic-1",
                    "namespace": null,
                    "status": "inProgress",
                    "tool": "inventory_count",
                    "type": "dynamicToolCall"
                },
                "startedAtMs": 1,
                "threadId": "thread-1",
                "turnId": "turn-dynamic-1"
            }),
        );
        assert!(matches!(
            guard.accept(&started),
            Ok(AiCodexAppServerInbound::DynamicToolLifecycle {
                completed: false,
                ..
            })
        ));

        let request = serde_json::to_vec(&json!({
            "id": 0,
            "method": "item/tool/call",
            "params": {
                "arguments": {"Limit": 3},
                "callId": "call-dynamic-1",
                "namespace": null,
                "threadId": "thread-1",
                "tool": "inventory_count",
                "turnId": "turn-dynamic-1"
            }
        }))
        .expect("request should encode");
        let call = match guard
            .accept(&request)
            .expect("exact call should be admitted")
        {
            AiCodexAppServerInbound::DynamicToolCall {
                request_id,
                thread_id,
                turn_id,
                call,
            } => {
                assert_eq!(request_id, 0);
                assert_eq!(thread_id, "thread-1");
                assert_eq!(turn_id, "turn-dynamic-1");
                call
            }
            _ => panic!("unexpected protocol value"),
        };
        let result = ProviderDynamicToolResult::new(&call, json!({"count": 3}))
            .expect("result should validate");
        let response = String::from_utf8(
            guard
                .dynamic_tool_response(0, &result)
                .expect("exact response should encode"),
        )
        .expect("response should be UTF-8");
        assert!(response.contains("\"success\":true"));
        assert!(response.contains("\\\"count\\\":3"));
        let completed = lifecycle_notification(
            "item/completed",
            json!({
                "item": {
                    "arguments": {"Limit": 3},
                    "contentItems": [{"type": "inputText", "text": "{\"count\":3}"}],
                    "durationMs": 2,
                    "id": "call-dynamic-1",
                    "namespace": null,
                    "status": "completed",
                    "success": true,
                    "tool": "inventory_count",
                    "type": "dynamicToolCall"
                },
                "completedAtMs": 3,
                "threadId": "thread-1",
                "turnId": "turn-dynamic-1"
            }),
        );
        assert!(matches!(
            guard.accept(&completed),
            Ok(AiCodexAppServerInbound::DynamicToolLifecycle {
                completed: true,
                ..
            })
        ));
        assert!(matches!(
            guard.dynamic_tool_response(0, &result),
            Err(ProviderError::Rejected)
        ));

        let unknown = serde_json::to_vec(&json!({
            "id": 42,
            "method": "item/tool/call",
            "params": {
                "arguments": {},
                "callId": "call-2",
                "namespace": null,
                "threadId": "thread-1",
                "tool": "unregistered",
                "turnId": "turn-dynamic-1"
            }
        }))
        .expect("request should encode");
        assert!(matches!(
            guard.accept(&unknown),
            Err(ProviderError::Rejected)
        ));

        let swapped_thread = serde_json::to_vec(&json!({
            "id": 43,
            "method": "item/tool/call",
            "params": {
                "arguments": {"Limit": 3},
                "callId": "call-dynamic-2",
                "namespace": null,
                "threadId": "thread-other",
                "tool": "inventory_count",
                "turnId": "turn-dynamic-1"
            }
        }))
        .expect("request should encode");
        assert!(matches!(
            guard.accept(&swapped_thread),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn retained_thread_protocol_creates_empty_resumes_exact_and_deletes_exact_cursor() {
        let mut empty_guard = initialized_protocol_actor();
        let create = String::from_utf8(
            empty_guard
                .start_persistent_empty_thread(
                    "codex-test-model",
                    ModelReasoningEffort::Unspecified,
                    &AiCodexAppServerBootstrapInstructions::disabled(),
                    &[],
                )
                .expect("empty retained thread should encode"),
        )
        .expect("frame should be UTF-8");
        assert!(create.contains("\"method\":\"thread/start\""));
        assert!(create.contains("\"ephemeral\":false"));
        assert!(create.contains("\"developerInstructions\":null"));
        assert!(create.contains("\"approvalPolicy\":\"never\""));
        assert!(create.contains("\"sandbox\":\"read-only\""));
        assert!(!create.contains("dynamicTools"));
        assert!(!create.contains("turn/start"));
        empty_guard
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-empty"}}}"#)
            .expect("persistent create response should bind");
        empty_guard
            .accept(&thread_started_notification("thread-retained-empty"))
            .expect("persistent create notification should bind");
        let empty_cursor = crate::AiProviderSessionCursor::new(
            "codex.app_server.thread.v2",
            "thread-retained-empty",
        )
        .expect("empty cursor should validate");
        empty_guard
            .delete_thread(&empty_cursor)
            .expect("persistent readiness thread should delete");
        assert!(matches!(
            empty_guard.accept(&thread_status_notification(
                "thread-retained-empty",
                json!({"type": "notLoaded"}),
            )),
            Err(ProviderError::Rejected)
        ));
        empty_guard
            .accept(br#"{"id":3,"result":{}}"#)
            .expect("persistent delete response should bind");
        assert!(matches!(
            empty_guard.accept(&thread_status_notification(
                "thread-retained-empty",
                json!({"type": "notLoaded"}),
            )),
            Err(ProviderError::Rejected)
        ));

        let input = AiCodexAppServerTurnInput::try_from_dynamic_request(dynamic_model_request())
            .expect("dynamic request should convert");
        let mut dynamic_create = initialized_protocol_actor();
        let create = String::from_utf8(
            dynamic_create
                .start_persistent_empty_thread(
                    "model-1",
                    ModelReasoningEffort::Unspecified,
                    &AiCodexAppServerBootstrapInstructions::disabled(),
                    input.tools(),
                )
                .expect("empty dynamic retained thread should encode"),
        )
        .expect("frame should be UTF-8");
        assert!(create.contains("\"dynamicTools\""));
        assert!(create.contains("\"inventory_count\""));
        assert!(!create.contains("turn/start"));
        dynamic_create
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
            .expect("persistent dynamic create response should bind");
        dynamic_create
            .accept(&thread_started_notification("thread-retained-1"))
            .expect("persistent dynamic create notification should bind");
        let direct = String::from_utf8(
            dynamic_create
                .start_turn("thread-retained-1", &input)
                .expect("newly bound persistent thread should start directly"),
        )
        .expect("direct turn frame should be UTF-8");
        assert!(direct.contains("\"method\":\"turn/start\""));
        assert!(!direct.contains("thread/resume"));

        let cursor =
            crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
                .expect("retained cursor should validate");
        let mut swapped_request = dynamic_model_request();
        swapped_request.model = "other-model".to_owned();
        let swapped_input = AiCodexAppServerTurnInput::try_from_dynamic_request(swapped_request)
            .expect("bounded swapped request should convert");
        assert!(matches!(
            dynamic_create.resume_thread(&cursor, &swapped_input),
            Err(ProviderError::Rejected)
        ));

        let mut guard = initialized_protocol_actor();
        let resume = String::from_utf8(
            guard
                .resume_thread(&cursor, &input)
                .expect("exact retained thread should resume"),
        )
        .expect("frame should be UTF-8");
        assert!(resume.contains("\"method\":\"thread/resume\""));
        assert!(resume.contains("\"threadId\":\"thread-retained-1\""));
        assert!(resume.contains("\"model\":\"model-1\""));
        assert!(resume.contains("\"approvalPolicy\":\"never\""));
        assert!(resume.contains("\"sandbox\":\"read-only\""));
        assert!(!resume.contains("dynamicTools"));
        assert!(!resume.contains("\"input\""));
        guard
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
            .expect("resume response should bind");
        guard
            .accept(&thread_started_notification("thread-retained-1"))
            .expect("resume notification should bind");

        let delete = String::from_utf8(
            guard
                .delete_thread(&cursor)
                .expect("exact retained thread should delete"),
        )
        .expect("frame should be UTF-8");
        assert!(delete.contains("\"method\":\"thread/delete\""));
        assert!(delete.contains("\"threadId\":\"thread-retained-1\""));
        guard
            .accept(br#"{"id":3,"result":{}}"#)
            .expect("delete response should bind");
        assert!(matches!(
            guard.accept(&thread_status_notification(
                "thread-retained-1",
                json!({"type": "notLoaded"}),
            )),
            Err(ProviderError::Rejected)
        ));

        let swapped = crate::AiProviderSessionCursor::new("other.thread", "thread-retained-1")
            .expect("bounded swapped cursor should construct");
        assert!(matches!(
            guard.resume_thread(&swapped, &input),
            Err(ProviderError::Rejected)
        ));
        assert!(matches!(
            guard.delete_thread(&swapped),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn changed_static_offering_has_real_fresh_thread_wire_and_no_retained_definition_override() {
        let semantic = dynamic_model_request();
        let original =
            AiCodexAppServerTurnInput::try_from_dynamic_request(semantic.clone()).unwrap();
        let mut with_image = semantic;
        let mut image_tool = with_image.tools[0].clone();
        image_tool.tool_id = "preview.image".into();
        image_tool.provider_name = "preview_image".into();
        image_tool.fingerprint = hex::encode(Sha256::digest(b"fixture-original-bound-image-tool"));
        with_image.tools.push(image_tool);
        let expanded = AiCodexAppServerTurnInput::try_from_dynamic_request(with_image).unwrap();
        let bootstrap = AiCodexAppServerBootstrapInstructions::disabled();
        let mut old = initialized_protocol_actor();
        let initial: Value = serde_json::from_slice(
            &old.start_persistent_empty_thread(
                "model-1",
                ModelReasoningEffort::Unspecified,
                &bootstrap,
                original.tools(),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(initial["method"], "thread/start");
        assert_eq!(
            initial["params"]["dynamicTools"].as_array().unwrap().len(),
            1
        );
        assert!(initial["params"].get("input").is_none());
        old.accept(br#"{"id":2,"result":{"thread":{"id":"offering-original"}}}"#)
            .unwrap();
        old.accept(&thread_started_notification("offering-original"))
            .unwrap();
        let cursor =
            crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "offering-original")
                .unwrap();
        assert!(
            old.resume_thread(&cursor, &expanded).is_err(),
            "retained definitions cannot be replaced in Rust alone"
        );
        let delete: Value = serde_json::from_slice(&old.delete_thread(&cursor).unwrap()).unwrap();
        assert_eq!(delete["method"], "thread/delete");
        assert_eq!(delete["params"]["threadId"], "offering-original");
        assert!(
            old.start_persistent_empty_thread(
                "model-1",
                ModelReasoningEffort::Unspecified,
                &bootstrap,
                expanded.tools()
            )
            .is_err(),
            "pending deletion does not admit another thread"
        );
        old.accept(br#"{"id":3,"result":{}}"#).unwrap();
        let mut fresh = initialized_protocol_actor();
        let replacement: Value = serde_json::from_slice(
            &fresh
                .start_persistent_empty_thread(
                    "model-1",
                    ModelReasoningEffort::Unspecified,
                    &bootstrap,
                    expanded.tools(),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(replacement["method"], "thread/start");
        let names = replacement["params"]["dynamicTools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(names, ["inventory_count", "preview_image"]);
        assert!(replacement["params"].get("input").is_none());
        assert!(replacement["params"].get("threadId").is_none());
        assert_eq!(replacement["params"]["model"], initial["params"]["model"]);
    }

    #[test]
    fn detached_cleanup_deletes_exact_cursor_without_resuming_it_first() {
        let cursor = crate::AiProviderSessionCursor::new(
            "codex.app_server.thread.v2",
            "thread-retained-detached-cleanup",
        )
        .expect("retained cursor should validate");
        let mut cleanup_guard = initialized_protocol_actor();

        let delete = String::from_utf8(
            cleanup_guard
                .delete_thread(&cursor)
                .expect("detached cleanup should encode the exact cursor"),
        )
        .expect("frame should be UTF-8");
        assert!(delete.contains("\"method\":\"thread/delete\""));
        assert!(delete.contains("\"threadId\":\"thread-retained-detached-cleanup\""));

        cleanup_guard
            .accept(br#"{"id":2,"result":{}}"#)
            .expect("correlated detached delete response should prove completion");
        assert!(matches!(
            cleanup_guard.delete_thread(&cursor),
            Err(ProviderError::Rejected)
        ));

        let mut malformed_response = initialized_protocol_actor();
        malformed_response
            .delete_thread(&cursor)
            .expect("detached cleanup should encode the exact cursor");
        assert!(matches!(
            malformed_response.accept(br#"{"id":2,"result":{"deleted":true}}"#),
            Err(ProviderError::Rejected)
        ));

        let mut bound_to_another_thread = initialized_protocol_actor();
        bound_to_another_thread
            .start_fresh_thread(&turn())
            .expect("thread start should encode");
        bound_to_another_thread
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-other"}}}"#)
            .expect("thread response should bind");
        bound_to_another_thread
            .accept(&thread_started_notification("thread-other"))
            .expect("thread notification should bind");
        assert!(matches!(
            bound_to_another_thread.delete_thread(&cursor),
            Err(ProviderError::Rejected)
        ));
    }

    /// Opt-in, content-discarding repeated-delete check. Use a synthetic absent
    /// cursor and a disposable home only; this sends no model turn.
    #[test]
    #[ignore = "requires a Codex binary, disposable home and synthetic absent thread cursor"]
    fn live_codex_cleanup_confirms_absence_after_rejected_delete() {
        fn peer() -> (LiveCodexProcess, AiCodexAppServerProtocolActor) {
            let executable = std::env::var("GRAPHQL_ORM_AI_CODEX_LIVE_BIN").unwrap();
            let home = PathBuf::from(std::env::var_os("GRAPHQL_ORM_AI_CODEX_LIVE_HOME").unwrap());
            assert!(PathBuf::from(&executable).is_absolute());
            let mut process = LiveCodexProcess::launch(&executable, home);
            let mut actor = AiCodexAppServerProtocolActor::new(MAXIMUM_FRAME_BYTES).unwrap();
            process.send(
                &actor
                    .initialize_with_dynamic_tools(
                        "graphql_orm_ai_cleanup_test",
                        "Cleanup test",
                        "0.121.0",
                    )
                    .unwrap(),
            );
            let mut initialized = false;
            for _ in 0..4 {
                match actor.accept(&process.receive()).unwrap() {
                    AiCodexAppServerInbound::Response {
                        method: "initialize",
                        ..
                    } => {
                        initialized = true;
                        break;
                    }
                    AiCodexAppServerInbound::RemoteControlDisabled => {}
                    _ => panic!("unexpected initialization outcome"),
                }
            }
            assert!(initialized);
            process.send(&actor.initialized().unwrap());
            (process, actor)
        }
        let cursor = crate::AiProviderSessionCursor::new(
            "codex.app_server.thread.v2",
            std::env::var("GRAPHQL_ORM_AI_CODEX_ABSENT_THREAD").unwrap(),
        )
        .unwrap();
        let (mut process, mut actor) = peer();
        process.send(&actor.delete_thread(&cursor).unwrap());
        let frame = loop {
            let frame = process.receive();
            if serde_json::from_slice::<Value>(&frame)
                .unwrap()
                .get("id")
                .is_some()
            {
                break frame;
            }
        };
        assert!(
            actor.accept(&frame).is_err(),
            "use a known absent synthetic thread to exercise rejected deletion"
        );
        drop(process);
        let (mut process, mut actor) = peer();
        process.send(&actor.begin_thread_absence_confirmation(&cursor).unwrap());
        let started = std::time::Instant::now();
        for _ in 0..MAXIMUM_THREAD_STATE_INDEX_PAGES + 4 {
            assert!(started.elapsed() < Duration::from_secs(30));
            match actor.accept(&process.receive()).unwrap() {
                AiCodexAppServerInbound::ThreadAbsenceScanContinue => {
                    process.send(&actor.continue_thread_absence_confirmation().unwrap())
                }
                AiCodexAppServerInbound::ThreadAbsenceConfirmed => return,
                AiCodexAppServerInbound::RemoteControlDisabled => {}
                _ => panic!("absence was not authoritatively confirmed"),
            }
        }
        panic!("absence scan did not converge within its bound");
    }

    #[test]
    fn detached_cleanup_never_interprets_invalid_request_as_absence() {
        let cursor = crate::AiProviderSessionCursor::new(
            "codex.app_server.thread.v2",
            "thread-retained-absent",
        )
        .unwrap();
        for message in [
            "no rollout found",
            "invalid request",
            "secret provider payload",
        ] {
            let mut actor = initialized_protocol_actor();
            actor.delete_thread(&cursor).unwrap();
            let frame = serde_json::to_vec(&json!({
                "id": 2, "error": {"code": -32600, "message": message},
            }))
            .unwrap();
            assert!(actor.accept(&frame).is_err());
            // The failed actor is discarded. A fresh actor must prove absence;
            // an arbitrary error in that scan must also remain fail-closed.
            let mut confirmation = initialized_protocol_actor();
            confirmation
                .begin_thread_absence_confirmation(&cursor)
                .unwrap();
            assert!(confirmation.accept(&frame).is_err());
        }
    }

    fn absence_scan_outcome(result: Value) -> Result<AiCodexAppServerInbound, ProviderError> {
        let cursor = crate::AiProviderSessionCursor::new(
            "codex.app_server.thread.v2",
            "thread-retained-absent",
        )
        .unwrap();
        let mut actor = initialized_protocol_actor();
        actor.begin_thread_absence_confirmation(&cursor).unwrap();
        actor.accept(&serde_json::to_vec(&json!({"id": 2, "result": result})).unwrap())
    }

    #[test]
    fn absence_scan_admits_the_read_states_real_peers_send() {
        // Real 0.165.0 and 0.166.0 pages carry `readStates`, which the generated
        // schema omits. Refusing it made every absence scan fail on a real peer.
        let read_state = json!({
            "firstUnread": {"turnId": "turn-1", "type": "provider read-marker text"},
            "revision": "1",
        });
        for page in [
            json!({"backwardsCursor": null, "data": [], "nextCursor": null, "readStates": {}}),
            json!({
                "data": [{"id": "another-thread", "turns": []}],
                "nextCursor": null,
                "readStates": {"another-thread": read_state},
            }),
        ] {
            let inbound = absence_scan_outcome(page).expect("a real page should validate");
            assert!(matches!(
                inbound,
                AiCodexAppServerInbound::ThreadAbsenceScanContinue
            ));
            assert!(!format!("{inbound:?}").contains("read-marker"));
        }
    }

    #[test]
    fn absence_scan_keeps_read_states_strict_and_never_proves_absence_from_them() {
        let entry = json!({"revision": "1"});
        let too_many = (0..=THREAD_STATE_INDEX_PAGE_SIZE)
            .map(|index| (format!("thread-{index}"), entry.clone()))
            .collect::<serde_json::Map<_, _>>();
        for read_states in [
            json!([]),
            json!("text"),
            json!(null),
            json!({"": entry}),
            json!({"thread\u{7}control": entry}),
            json!({"another-thread": "not an object"}),
            Value::Object(too_many),
        ] {
            assert!(
                absence_scan_outcome(
                    json!({"data": [], "nextCursor": null, "readStates": read_states})
                )
                .is_err(),
                "{read_states} should be refused"
            );
        }
        assert!(
            absence_scan_outcome(json!({"data": [], "nextCursor": null, "other": {}})).is_err(),
            "unknown page keys stay refused"
        );
        // A read state naming the target means the peer still knows the thread.
        assert!(matches!(
            absence_scan_outcome(json!({
                "data": [],
                "nextCursor": null,
                "readStates": {"thread-retained-absent": entry},
            })),
            Ok(AiCodexAppServerInbound::ThreadAbsenceTargetPresent)
        ));
    }

    #[test]
    fn detached_cleanup_confirms_absence_only_after_both_state_index_partitions() {
        let cursor = crate::AiProviderSessionCursor::new(
            "codex.app_server.thread.v2",
            "thread-retained-absent",
        )
        .expect("retained cursor should validate");
        let mut actor = initialized_protocol_actor();

        let first = serde_json::from_slice::<Value>(
            &actor
                .begin_thread_absence_confirmation(&cursor)
                .expect("absence scan should start"),
        )
        .expect("first scan frame should be JSON");
        assert_eq!(first["method"], "thread/list");
        assert_eq!(first["params"]["archived"], false);
        assert_eq!(first["params"]["limit"], THREAD_STATE_INDEX_PAGE_SIZE);
        assert_eq!(first["params"]["sortDirection"], "desc");
        assert_eq!(first["params"]["sortKey"], "created_at");
        assert_eq!(
            first["params"]["sourceKinds"],
            json!(ALL_THREAD_SOURCE_KINDS)
        );
        assert_eq!(first["params"]["useStateDbOnly"], true);
        assert!(first["params"].get("cursor").is_none());

        let first_page = serde_json::to_vec(&json!({
            "id": 2,
            "result": {
                "backwardsCursor": "previous-page",
                "data": [{
                    "id": "another-thread",
                    "preview": "provider content must be discarded",
                    "turns": [],
                }],
                "nextCursor": "next-page",
            }
        }))
        .expect("page should encode");
        let inbound = actor
            .accept(&first_page)
            .expect("first page should validate");
        assert!(matches!(
            inbound,
            AiCodexAppServerInbound::ThreadAbsenceScanContinue
        ));
        assert!(!format!("{inbound:?}").contains("provider content"));

        let second = serde_json::from_slice::<Value>(
            &actor
                .continue_thread_absence_confirmation()
                .expect("next active page should encode"),
        )
        .expect("second scan frame should be JSON");
        assert_eq!(second["params"]["archived"], false);
        assert_eq!(second["params"]["cursor"], "next-page");
        assert!(matches!(
            actor.accept(br#"{"id":3,"result":{"data":[],"nextCursor":null}}"#),
            Ok(AiCodexAppServerInbound::ThreadAbsenceScanContinue)
        ));

        let archived = serde_json::from_slice::<Value>(
            &actor
                .continue_thread_absence_confirmation()
                .expect("archived partition should encode"),
        )
        .expect("archived frame should be JSON");
        assert_eq!(archived["params"]["archived"], true);
        assert!(archived["params"].get("cursor").is_none());
        assert!(matches!(
            actor.accept(br#"{"id":4,"result":{"data":[],"nextCursor":null}}"#),
            Ok(AiCodexAppServerInbound::ThreadAbsenceConfirmed)
        ));
        assert!(matches!(
            actor.continue_thread_absence_confirmation(),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn detached_cleanup_state_index_scan_fails_closed_on_presence_or_bad_pagination() {
        let cursor = crate::AiProviderSessionCursor::new(
            "codex.app_server.thread.v2",
            "thread-retained-present",
        )
        .expect("retained cursor should validate");
        let mut present = initialized_protocol_actor();
        present
            .begin_thread_absence_confirmation(&cursor)
            .expect("presence scan should start");
        assert!(matches!(
            present.accept(
                br#"{"id":2,"result":{"data":[{"id":"thread-retained-present","preview":"secret","turns":[]}]}}"#,
            ),
            Ok(AiCodexAppServerInbound::ThreadAbsenceTargetPresent)
        ));

        let mut turns = initialized_protocol_actor();
        turns
            .begin_thread_absence_confirmation(&cursor)
            .expect("turn-content scan should start");
        assert!(matches!(
            turns.accept(
                br#"{"id":2,"result":{"data":[{"id":"other","turns":[{"id":"turn-1"}]}]}}"#,
            ),
            Err(ProviderError::Rejected)
        ));

        let mut repeated = initialized_protocol_actor();
        repeated
            .begin_thread_absence_confirmation(&cursor)
            .expect("pagination scan should start");
        assert!(matches!(
            repeated.accept(
                br#"{"id":2,"result":{"data":[{"id":"other","turns":[]}],"nextCursor":"repeat"}}"#,
            ),
            Ok(AiCodexAppServerInbound::ThreadAbsenceScanContinue)
        ));
        repeated
            .continue_thread_absence_confirmation()
            .expect("first repeated cursor use should encode");
        assert!(matches!(
            repeated.accept(
                br#"{"id":3,"result":{"data":[{"id":"other-2","turns":[]}],"nextCursor":"repeat"}}"#,
            ),
            Ok(AiCodexAppServerInbound::ThreadAbsenceScanContinue)
        ));
        assert!(matches!(
            repeated.continue_thread_absence_confirmation(),
            Err(ProviderError::Rejected)
        ));

        let mut empty_page_cursor = initialized_protocol_actor();
        empty_page_cursor
            .begin_thread_absence_confirmation(&cursor)
            .expect("empty-page scan should start");
        assert!(matches!(
            empty_page_cursor.accept(br#"{"id":2,"result":{"data":[],"nextCursor":"impossible"}}"#),
            Err(ProviderError::Rejected)
        ));

        let mut exhausted = initialized_protocol_actor();
        exhausted
            .begin_thread_absence_confirmation(&cursor)
            .expect("bounded scan should start");
        assert!(matches!(
            exhausted.accept(
                br#"{"id":2,"result":{"data":[{"id":"other","turns":[]}],"nextCursor":"bounded"}}"#,
            ),
            Ok(AiCodexAppServerInbound::ThreadAbsenceScanContinue)
        ));
        exhausted
            .thread_absence_scan
            .as_mut()
            .expect("scan should remain active")
            .pages = MAXIMUM_THREAD_STATE_INDEX_PAGES;
        assert!(matches!(
            exhausted.continue_thread_absence_confirmation(),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    #[ignore = "requires the reviewed Codex CLI 0.147.0 binary"]
    fn generated_codex_0147_schema_places_effort_only_on_turn_start() {
        let executable = std::env::var("GRAPHQL_ORM_AI_CODEX_0147_BIN")
            .expect("set GRAPHQL_ORM_AI_CODEX_0147_BIN to the reviewed absolute binary path");
        assert!(PathBuf::from(&executable).is_absolute());
        let version = Command::new(&executable)
            .arg("--version")
            .env_clear()
            .output()
            .expect("reviewed Codex version should execute");
        assert!(version.status.success());
        assert_eq!(
            String::from_utf8(version.stdout)
                .expect("version should be UTF-8")
                .trim(),
            "codex-cli 0.147.0"
        );
        let output =
            std::env::temp_dir().join(format!("graphql-orm-ai-codex-schema-{}", Uuid::new_v4()));
        std::fs::create_dir(&output).expect("unique schema output directory should create");
        let status = Command::new(&executable)
            .args(["app-server", "generate-json-schema", "--out"])
            .arg(&output)
            .env_clear()
            .status()
            .expect("reviewed Codex schema generator should execute");
        assert!(status.success());
        let schema: Value = serde_json::from_slice(
            &std::fs::read(output.join("v2/TurnStartParams.json"))
                .expect("generated TurnStartParams schema should exist"),
        )
        .expect("generated TurnStartParams schema should be JSON");
        assert_eq!(
            schema.pointer("/definitions/ReasoningEffort/type"),
            Some(&json!("string"))
        );
        assert_eq!(
            schema.pointer("/definitions/ReasoningEffort/minLength"),
            Some(&json!(1))
        );
        assert_eq!(
            schema.pointer("/properties/effort/anyOf/0/$ref"),
            Some(&json!("#/definitions/ReasoningEffort"))
        );
        assert!(
            schema
                .pointer("/properties/effort/description")
                .and_then(Value::as_str)
                .is_some_and(|description| description.contains("this turn and subsequent turns"))
        );
        assert!(
            !schema["required"]
                .as_array()
                .expect("required set should be an array")
                .contains(&json!("effort"))
        );
        std::fs::remove_dir_all(&output).expect("temporary schema directory should remove");
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "requires a reviewed Codex CLI 0.147.0 binary and disposable configured home"]
    async fn live_codex_0147_bound_first_turn_then_later_resume_uses_strict_actor() {
        let executable = std::env::var("GRAPHQL_ORM_AI_CODEX_0147_BIN")
            .expect("set GRAPHQL_ORM_AI_CODEX_0147_BIN to the reviewed absolute binary path");
        assert!(PathBuf::from(&executable).is_absolute());
        let version = Command::new(&executable)
            .arg("--version")
            .env_clear()
            .output()
            .expect("reviewed Codex version should execute");
        assert!(version.status.success());
        assert_eq!(
            String::from_utf8(version.stdout)
                .expect("version should be UTF-8")
                .trim(),
            "codex-cli 0.147.0"
        );

        let configured_home = PathBuf::from(
            std::env::var_os("GRAPHQL_ORM_AI_CODEX_0147_HOME")
                .expect("set GRAPHQL_ORM_AI_CODEX_0147_HOME to a disposable configured home"),
        );
        let mut process = LiveCodexProcess::launch(&executable, configured_home.clone());
        let mut actor =
            AiCodexAppServerProtocolActor::new(MAXIMUM_FRAME_BYTES).expect("actor should validate");
        process.send(
            &actor
                .initialize_with_dynamic_tools(
                    "graphql_orm_ai_live_test",
                    "GraphQL ORM AI live test",
                    "0.147.0",
                )
                .expect("initialize should encode"),
        );
        loop {
            match actor
                .accept(&process.receive())
                .expect("initialization frame should be strictly admitted")
            {
                AiCodexAppServerInbound::Response {
                    method: "initialize",
                    ..
                } => break,
                AiCodexAppServerInbound::RemoteControlDisabled => {}
                other => panic!("unexpected initialization frame: {other:?}"),
            }
        }
        process.send(
            &actor
                .initialized()
                .expect("initialized notification should encode"),
        );
        process.send(
            &actor
                .start_persistent_empty_thread(
                    "gpt-5.4",
                    ModelReasoningEffort::High,
                    &bootstrap_instructions(),
                    &[dynamic_tool()],
                )
                .expect("persistent thread start should encode"),
        );

        let mut response_thread_id = None;
        let mut notification_thread_id = None;
        for _ in 0..8 {
            let frame = process.receive();
            let inbound = actor.accept(&frame).unwrap_or_else(|error| {
                let envelope: Value = serde_json::from_slice(&frame)
                    .expect("rejected live frame should remain valid JSON");
                let keys = envelope
                    .as_object()
                    .map(|object| object.keys().cloned().collect::<Vec<_>>());
                panic!(
                    "thread lifecycle frame was rejected: {error:?}; method={:?}; keys={keys:?}",
                    envelope.get("method").and_then(Value::as_str),
                );
            });
            match inbound {
                AiCodexAppServerInbound::RemoteControlDisabled => {}
                AiCodexAppServerInbound::Response {
                    method: "thread/start",
                    result,
                    ..
                } => {
                    response_thread_id = Some(
                        nested_reference(&result, "thread", "id")
                            .expect("response thread should be valid")
                            .to_owned(),
                    );
                }
                AiCodexAppServerInbound::Notification { method, params }
                    if method == "thread/started" =>
                {
                    notification_thread_id = Some(
                        nested_reference(&params, "thread", "id")
                            .expect("notification thread should be valid")
                            .to_owned(),
                    );
                }
                other => panic!("unexpected thread lifecycle frame: {other:?}"),
            }
            if response_thread_id.is_some() && notification_thread_id.is_some() {
                break;
            }
        }
        assert_eq!(response_thread_id, notification_thread_id);
        let thread_id = response_thread_id.expect("both thread lifecycle frames should arrive");
        let cursor = crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", thread_id)
            .expect("live thread cursor should validate");
        let mut live_request = dynamic_model_request();
        live_request.model = "gpt-5.4".to_owned();
        live_request.instructions.clear();
        live_request.reasoning_effort = ModelReasoningEffort::High;
        live_request.input = vec![ModelInputBlock::Text {
            text: "Call inventory_count exactly once with Limit set to 3, then report the count."
                .to_owned(),
        }];
        live_request.maximum_output_tokens = Some(128);
        let input = AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
            live_request,
            &bootstrap_instructions(),
        )
        .expect("live retained dynamic input should validate");

        let first_turn = actor
            .start_turn(cursor.expose_to_provider_adapter(), &input)
            .expect("newly bound thread should start its first turn without resume");
        let first_turn_json: Value =
            serde_json::from_slice(&first_turn).expect("first turn should be JSON");
        assert_eq!(
            first_turn_json.pointer("/params/effort"),
            Some(&json!("high"))
        );
        process.send(&first_turn);
        let mut turn_response_observed = false;
        let mut turn_started_observed = false;
        let mut turn_completed_observed = false;
        let mut dynamic_tool_calls = 0;
        for _ in 0..64 {
            let frame = process.receive();
            let inbound = actor.accept(&frame).unwrap_or_else(|error| {
                let envelope: Value = serde_json::from_slice(&frame)
                    .expect("rejected turn frame should remain valid JSON");
                let params_keys = envelope
                    .get("params")
                    .and_then(Value::as_object)
                    .map(|object| object.keys().cloned().collect::<Vec<_>>());
                let item = envelope.pointer("/params/item");
                let item_keys = item
                    .and_then(Value::as_object)
                    .map(|object| object.keys().cloned().collect::<Vec<_>>());
                panic!(
                    "retained turn frame was rejected: {error:?}; id_is_unsigned={}; method={:?}; params_keys={params_keys:?}; active_thread_matches={}; active_turn_matches={}; started_dynamic_call_count={}; item_type={:?}; item_keys={item_keys:?}",
                    envelope.get("id").and_then(Value::as_u64).is_some(),
                    envelope.get("method").and_then(Value::as_str),
                    envelope.pointer("/params/threadId").and_then(Value::as_str)
                        == actor.active_thread_id.as_deref(),
                    envelope.pointer("/params/turnId").and_then(Value::as_str)
                        == actor.active_turn_id.as_deref(),
                    actor.started_dynamic_calls.len(),
                    item.and_then(|item| item.get("type")).and_then(Value::as_str),
                );
            });
            match inbound {
                AiCodexAppServerInbound::Response {
                    method: "turn/start",
                    ..
                } => turn_response_observed = true,
                AiCodexAppServerInbound::Notification { method, .. }
                    if method == "turn/started" =>
                {
                    turn_started_observed = true;
                }
                AiCodexAppServerInbound::Notification { method, .. }
                    if method == "turn/completed" =>
                {
                    turn_completed_observed = true;
                }
                AiCodexAppServerInbound::DynamicToolCall {
                    request_id, call, ..
                } => {
                    dynamic_tool_calls += 1;
                    let result = LiveDynamicResponder
                        .respond(call)
                        .await
                        .expect("live responder should bind to the exact canonical call");
                    process.send(
                        &actor
                            .dynamic_tool_response(request_id, &result)
                            .expect("live dynamic response should encode"),
                    );
                }
                AiCodexAppServerInbound::DynamicToolLifecycle { .. } => {}
                AiCodexAppServerInbound::RuntimeWarning => {}
                AiCodexAppServerInbound::ReasoningLifecycle { .. } => {}
                AiCodexAppServerInbound::Notification { .. } => {}
                other => panic!("unexpected retained turn frame: {other:?}"),
            }
            if turn_completed_observed {
                break;
            }
        }
        assert!(turn_response_observed);
        assert!(turn_started_observed);
        assert!(turn_completed_observed);
        assert_eq!(dynamic_tool_calls, 1);

        drop(process);
        let mut process = LiveCodexProcess::launch(&executable, configured_home);
        let mut actor = AiCodexAppServerProtocolActor::new(MAXIMUM_FRAME_BYTES)
            .expect("resume actor should validate");
        process.send(
            &actor
                .initialize_with_dynamic_tools(
                    "graphql_orm_ai_live_test",
                    "GraphQL ORM AI live test",
                    "0.147.0",
                )
                .expect("resume initialize should encode"),
        );
        loop {
            match actor
                .accept(&process.receive())
                .expect("resume initialization frame should be admitted")
            {
                AiCodexAppServerInbound::Response {
                    method: "initialize",
                    ..
                } => break,
                AiCodexAppServerInbound::RemoteControlDisabled => {}
                other => panic!("unexpected resume initialization frame: {other:?}"),
            }
        }
        process.send(
            &actor
                .initialized()
                .expect("resume initialized notification should encode"),
        );
        process.send(
            &actor
                .resume_thread(&cursor, &input)
                .expect("later process should resume the committed thread"),
        );
        let mut resume_response_observed = false;
        let mut resume_notification_observed = false;
        for _ in 0..8 {
            let frame = process
                .frames
                .recv_timeout(Duration::from_secs(10))
                .unwrap_or_else(|error| {
                    panic!(
                        "resume lifecycle timed out: {error:?}; response_observed={resume_response_observed}; notification_observed={resume_notification_observed}; phase={:?}",
                        actor.thread_lifecycle_phase,
                    )
                });
            let inbound = actor.accept(&frame).unwrap_or_else(|error| {
                let envelope: Value = serde_json::from_slice(&frame)
                    .expect("rejected resume frame should remain valid JSON");
                let keys = envelope
                    .as_object()
                    .map(|object| object.keys().cloned().collect::<Vec<_>>());
                let params_keys = envelope
                    .get("params")
                    .and_then(Value::as_object)
                    .map(|object| object.keys().cloned().collect::<Vec<_>>());
                let thread_matches = envelope
                    .pointer("/params/threadId")
                    .and_then(Value::as_str)
                    == Some(cursor.expose_to_provider_adapter());
                let usage_keys = envelope
                    .pointer("/params/tokenUsage")
                    .and_then(Value::as_object)
                    .map(|object| object.keys().cloned().collect::<Vec<_>>());
                let last_keys = envelope
                    .pointer("/params/tokenUsage/last")
                    .and_then(Value::as_object)
                    .map(|object| object.keys().cloned().collect::<Vec<_>>());
                let total_keys = envelope
                    .pointer("/params/tokenUsage/total")
                    .and_then(Value::as_object)
                    .map(|object| object.keys().cloned().collect::<Vec<_>>());
                let turn_valid = envelope
                    .pointer("/params/turnId")
                    .and_then(Value::as_str)
                    .is_some_and(valid_reference);
                panic!(
                    "later resume frame was rejected: {error:?}; method={:?}; keys={keys:?}; params_keys={params_keys:?}; thread_matches={thread_matches}; turn_valid={turn_valid}; usage_keys={usage_keys:?}; last_keys={last_keys:?}; total_keys={total_keys:?}; phase={:?}; snapshot_observed={}",
                    envelope.get("method").and_then(Value::as_str),
                    actor.thread_lifecycle_phase,
                    actor.retained_usage_snapshot_observed,
                );
            });
            match inbound {
                AiCodexAppServerInbound::Response {
                    method: "thread/resume",
                    result,
                    ..
                } => {
                    assert_eq!(
                        nested_reference(&result, "thread", "id")
                            .expect("resume response thread should validate"),
                        cursor.expose_to_provider_adapter()
                    );
                    resume_response_observed = true;
                }
                AiCodexAppServerInbound::Notification { method, params }
                    if method == "thread/started" =>
                {
                    assert_eq!(
                        nested_reference(&params, "thread", "id")
                            .expect("resume notification thread should validate"),
                        cursor.expose_to_provider_adapter()
                    );
                    resume_notification_observed = true;
                }
                AiCodexAppServerInbound::RemoteControlDisabled => {}
                AiCodexAppServerInbound::RetainedResumeUsageSnapshot => {
                    resume_notification_observed = true;
                }
                other => panic!("unexpected later resume frame: {other:?}"),
            }
            if resume_response_observed && resume_notification_observed {
                break;
            }
        }
        assert!(resume_response_observed && resume_notification_observed);

        let second_turn = actor
            .start_turn(cursor.expose_to_provider_adapter(), &input)
            .expect("resumed thread should start a second turn");
        let second_turn_json: Value =
            serde_json::from_slice(&second_turn).expect("second turn should be JSON");
        assert_eq!(
            second_turn_json.pointer("/params/effort"),
            Some(&json!("high"))
        );
        process.send(&second_turn);
        let mut second_completed = false;
        let mut second_dynamic_tool_calls = 0;
        for _ in 0..64 {
            match actor
                .accept(&process.receive())
                .expect("second turn frame should be admitted")
            {
                AiCodexAppServerInbound::DynamicToolCall {
                    request_id, call, ..
                } => {
                    second_dynamic_tool_calls += 1;
                    let result = LiveDynamicResponder
                        .respond(call)
                        .await
                        .expect("resumed responder should bind to the exact canonical call");
                    process.send(
                        &actor
                            .dynamic_tool_response(request_id, &result)
                            .expect("second dynamic response should encode"),
                    );
                }
                AiCodexAppServerInbound::Notification { method, .. }
                    if method == "turn/completed" =>
                {
                    second_completed = true
                }
                AiCodexAppServerInbound::Response { .. }
                | AiCodexAppServerInbound::Notification { .. }
                | AiCodexAppServerInbound::DynamicToolLifecycle { .. }
                | AiCodexAppServerInbound::RuntimeWarning
                | AiCodexAppServerInbound::ReasoningLifecycle { .. } => {}
                other => panic!("unexpected second turn frame: {other:?}"),
            }
            if second_completed {
                break;
            }
        }
        assert!(second_completed);
        assert_eq!(second_dynamic_tool_calls, 1);

        process.send(
            &actor
                .delete_thread(&cursor)
                .expect("live readiness thread delete should encode"),
        );
        let mut delete_response_observed = false;
        for _ in 0..4 {
            let frame = process.receive();
            let inbound = actor.accept(&frame).unwrap_or_else(|error| {
                let envelope: Value = serde_json::from_slice(&frame)
                    .expect("rejected delete frame should remain valid JSON");
                let keys = envelope
                    .as_object()
                    .map(|object| object.keys().cloned().collect::<Vec<_>>());
                panic!(
                    "delete frame was rejected: {error:?}; method={:?}; keys={keys:?}",
                    envelope.get("method").and_then(Value::as_str),
                );
            });
            match inbound {
                AiCodexAppServerInbound::Response {
                    method: "thread/delete",
                    ..
                } => delete_response_observed = true,
                other => panic!("unexpected delete frame: {other:?}"),
            }
            if delete_response_observed {
                break;
            }
        }
        assert!(delete_response_observed);
    }

    /// Writes one raw peer frame for later shape review. Only the disposable
    /// path the operator names receives it; nothing is logged otherwise.
    fn record_live_frame(log: &mut Option<std::fs::File>, frame: &[u8]) {
        if let Some(log) = log {
            log.write_all(frame).expect("frame log should write");
            log.write_all(b"\n").expect("frame log should write");
        }
    }

    /// Real read-only turn through the strict actor on any installed Codex.
    ///
    /// Reasoning is the assertion: a prompt that emits none proves nothing about
    /// the lifecycle frames, so the test fails rather than passing vacuously.
    ///
    /// ```text
    /// GRAPHQL_ORM_AI_CODEX_LIVE_BIN=/absolute/path/to/codex
    /// GRAPHQL_ORM_AI_CODEX_LIVE_HOME=/absolute/path/to/disposable/home
    /// GRAPHQL_ORM_AI_CODEX_LIVE_MODEL=<model>          # required
    /// GRAPHQL_ORM_AI_CODEX_LIVE_SCENARIO=reasoning     # or read_state, dynamic, web_search, sleep
    /// GRAPHQL_ORM_AI_CODEX_LIVE_FRAME_LOG=/absolute/path/frames.jsonl  # optional, disabled for read_state
    /// ```
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "requires an installed Codex CLI and a disposable configured home"]
    async fn live_codex_turn_reaches_authoritative_completion_through_strict_actor() {
        let executable = std::env::var("GRAPHQL_ORM_AI_CODEX_LIVE_BIN")
            .expect("set GRAPHQL_ORM_AI_CODEX_LIVE_BIN to an absolute binary path");
        assert!(PathBuf::from(&executable).is_absolute());
        let configured_home = PathBuf::from(
            std::env::var_os("GRAPHQL_ORM_AI_CODEX_LIVE_HOME")
                .expect("set GRAPHQL_ORM_AI_CODEX_LIVE_HOME to a disposable configured home"),
        );
        let model = std::env::var("GRAPHQL_ORM_AI_CODEX_LIVE_MODEL")
            .expect("set GRAPHQL_ORM_AI_CODEX_LIVE_MODEL to a model the account can use");
        let scenario = std::env::var("GRAPHQL_ORM_AI_CODEX_LIVE_SCENARIO")
            .unwrap_or_else(|_| "reasoning".to_owned());
        // Ignored payloads must never reach raw diagnostic recordings either.
        let mut frame_log = if scenario == "read_state" {
            None
        } else {
            std::env::var_os("GRAPHQL_ORM_AI_CODEX_LIVE_FRAME_LOG")
                .map(|path| std::fs::File::create(path).expect("frame log should be creatable"))
        };

        let mut request = dynamic_model_request();
        request.model = model;
        request.reasoning_effort = ModelReasoningEffort::Medium;
        request.maximum_output_tokens = Some(4_096);
        let reasoning_prompt = "A farmer has 17 sheep. All but 9 run away, then he buys twice as \
            many as remain and sells a third of the total. Work it out carefully and answer with \
            the final count only.";
        let profile = AiCodexAppServerLaunchProfile::experimental_dynamic_tools_only_v1(
            AiCodexAppServerModelToolMode::Direct,
        )
        .expect("direct-tool live profile should validate");
        let (profile, prompt) = match scenario.as_str() {
            "reasoning" | "read_state" => {
                request.tools = Vec::new();
                (
                    AiCodexAppServerLaunchProfile::strict_text_only_v1(),
                    reasoning_prompt.to_owned(),
                )
            }
            "dynamic" => (
                profile,
                "Call inventory_count exactly once with Limit set to 3, then report the count."
                    .to_owned(),
            ),
            "sleep" => (
                profile,
                "Call the clock.sleep tool to wait one second before answering, then say done."
                    .to_owned(),
            ),
            "web_search" => {
                request.builtin_tools = vec![ModelBuiltinTool::WebSearch {
                    domains: ModelWebSearchDomainPolicy::PublicWeb,
                }];
                request.maximum_builtin_tool_calls = Some(4);
                (
                    profile.with_web_search(true),
                    "Use web search to find the current stable Rust version, then state it."
                        .to_owned(),
                )
            }
            other => panic!("unknown live scenario: {other}"),
        };
        request.input = vec![ModelInputBlock::Text { text: prompt }];
        let bootstrap = bootstrap_instructions();
        request.instructions.clear();
        let input = if request.tools.is_empty() {
            AiCodexAppServerTurnInput::try_from_retained_model_request(request, &bootstrap)
        } else {
            AiCodexAppServerTurnInput::try_from_retained_dynamic_request(request, &bootstrap)
        }
        .expect("live retained input should validate");

        let mut process =
            LiveCodexProcess::launch_with_profile(&executable, configured_home.clone(), profile);
        let mut actor =
            AiCodexAppServerProtocolActor::new(MAXIMUM_FRAME_BYTES).expect("actor should validate");
        if scenario == "read_state" {
            actor = actor.with_ignored_read_state_notifications();
        }
        let mut initialize = actor
            .initialize_with_dynamic_tools(
                "graphql_orm_ai_live_test",
                "GraphQL ORM AI live test",
                "1.0.0",
            )
            .expect("initialize should encode");
        if scenario == "read_state" {
            // Test-only probe: production negotiation continues to suppress this
            // method. Exercise a real peer emitting the reviewed payload.
            let mut value: Value = serde_json::from_slice(&initialize).unwrap();
            value["params"]["capabilities"]["optOutNotificationMethods"]
                .as_array_mut()
                .unwrap()
                .retain(|method| method != "thread/readState/changed");
            initialize = serde_json::to_vec(&value).unwrap();
            initialize.push(b'\n');
        }
        process.send(&initialize);
        loop {
            let frame = process.receive();
            record_live_frame(&mut frame_log, &frame);
            match actor
                .accept(&frame)
                .expect("initialization frame should be strictly admitted")
            {
                AiCodexAppServerInbound::Response {
                    method: "initialize",
                    ..
                } => break,
                AiCodexAppServerInbound::RemoteControlDisabled => {}
                other => panic!("unexpected initialization frame: {other:?}"),
            }
        }
        process.send(
            &actor
                .initialized()
                .expect("initialized notification should encode"),
        );
        process.send(
            &actor
                .start_persistent_empty_thread_with_web_search(
                    input.model(),
                    input.reasoning_effort(),
                    &bootstrap,
                    input.tools(),
                    input.web_search(),
                )
                .expect("persistent thread start should encode"),
        );
        let mut response_thread_id = None;
        let mut notification_thread_id = None;
        for _ in 0..8 {
            let frame = process.receive();
            record_live_frame(&mut frame_log, &frame);
            match actor
                .accept(&frame)
                .expect("thread frame should be admitted")
            {
                AiCodexAppServerInbound::Response {
                    method: "thread/start",
                    result,
                    ..
                } => {
                    response_thread_id = Some(
                        nested_reference(&result, "thread", "id")
                            .expect("response thread identity should validate")
                            .to_owned(),
                    );
                }
                AiCodexAppServerInbound::Notification { method, params }
                    if method == "thread/started" =>
                {
                    notification_thread_id = Some(
                        nested_reference(&params, "thread", "id")
                            .expect("notification thread identity should validate")
                            .to_owned(),
                    );
                }
                _ => {}
            }
            if response_thread_id.is_some() && notification_thread_id.is_some() {
                break;
            }
        }
        assert_eq!(response_thread_id, notification_thread_id);
        let thread_id = response_thread_id.expect("both thread lifecycle frames should arrive");
        process.send(
            &actor
                .start_turn(&thread_id, &input)
                .expect("live turn should encode"),
        );

        let mut reasoning_completions = 0_u32;
        let mut dynamic_completions = 0_u32;
        let mut web_search_completions = 0_u32;
        let mut agent_message_completions = 0_u32;
        let mut sleep_completions = 0_u32;
        let mut turn_status = None;
        for _ in 0..4_096 {
            let frame = process
                .frames
                .recv_timeout(Duration::from_secs(180))
                .expect("app-server should finish the turn within the live-test bound");
            record_live_frame(&mut frame_log, &frame);
            let inbound = actor.accept(&frame).unwrap_or_else(|error| {
                let envelope: Value =
                    serde_json::from_slice(&frame).expect("rejected frame should be JSON");
                let item = envelope.pointer("/params/item");
                panic!(
                    "live frame was rejected: {error:?}; method={:?}; item_type={:?}; item_keys={:?}",
                    envelope.get("method").and_then(Value::as_str),
                    item.and_then(|item| item.get("type")).and_then(Value::as_str),
                    item.and_then(Value::as_object)
                        .map(|item| item.keys().cloned().collect::<Vec<_>>()),
                )
            });
            match inbound {
                AiCodexAppServerInbound::ReasoningLifecycle { completed: true } => {
                    reasoning_completions += 1;
                }
                AiCodexAppServerInbound::DynamicToolLifecycle {
                    completed: true, ..
                } => dynamic_completions += 1,
                AiCodexAppServerInbound::WebSearchLifecycle {
                    completed: true, ..
                } => web_search_completions += 1,
                AiCodexAppServerInbound::DynamicToolCall {
                    request_id, call, ..
                } => {
                    let result = LiveDynamicResponder
                        .respond(call)
                        .await
                        .expect("live responder should bind to the exact canonical call");
                    process.send(
                        &actor
                            .dynamic_tool_response(request_id, &result)
                            .expect("live dynamic response should encode"),
                    );
                }
                AiCodexAppServerInbound::Notification { method, params } => {
                    if method == "item/completed" {
                        match params.pointer("/item/type").and_then(Value::as_str) {
                            Some("agentMessage") => agent_message_completions += 1,
                            Some("sleep") => sleep_completions += 1,
                            _ => {}
                        }
                    }
                    if method == "turn/completed" {
                        turn_status = params
                            .pointer("/turn/status")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        break;
                    }
                }
                _ => {}
            }
        }
        if scenario == "read_state" {
            // Some peers publish the marker immediately after turn/completed.
            for _ in 0..32 {
                if actor.ignored_notification_count() > 0 {
                    break;
                }
                let frame = process.receive();
                actor
                    .accept(&frame)
                    .expect("post-turn frames must remain admitted");
            }
            assert!(
                actor.ignored_notification_count() > 0,
                "peer emitted no read marker"
            );
        }
        assert_eq!(turn_status.as_deref(), Some("completed"));
        assert!(agent_message_completions > 0, "no agent message completed");
        match scenario.as_str() {
            "reasoning" | "read_state" => assert!(
                reasoning_completions > 0,
                "prompt emitted no reasoning, so this run proves nothing"
            ),
            "dynamic" => assert_eq!(dynamic_completions, 1),
            "web_search" => assert!(web_search_completions > 0, "no web search completed"),
            _ => assert!(sleep_completions > 0, "no sleep item completed"),
        }
        if std::env::var_os("GRAPHQL_ORM_AI_CODEX_LIVE_CLEANUP").is_some() {
            drop(process);
            live_cleanup_converges(&executable, &configured_home, &thread_id);
        }
    }

    fn live_cleanup_peer(
        executable: &str,
        home: &std::path::Path,
    ) -> (LiveCodexProcess, AiCodexAppServerProtocolActor) {
        let mut process = LiveCodexProcess::launch(executable, home.to_path_buf());
        let mut actor = AiCodexAppServerProtocolActor::new(MAXIMUM_FRAME_BYTES).unwrap();
        process.send(
            &actor
                .initialize_with_dynamic_tools("graphql_orm_ai_cleanup", "Cleanup test", "1.0.0")
                .unwrap(),
        );
        loop {
            match actor.accept(&process.receive()).unwrap() {
                AiCodexAppServerInbound::Response {
                    method: "initialize",
                    ..
                } => break,
                AiCodexAppServerInbound::RemoteControlDisabled => {}
                other => panic!("unexpected initialization frame: {other:?}"),
            }
        }
        process.send(&actor.initialized().unwrap());
        (process, actor)
    }

    /// Whether a fresh process's bounded scan proves the thread absent.
    fn live_absence_confirmed(
        executable: &str,
        home: &std::path::Path,
        cursor: &crate::AiProviderSessionCursor,
    ) -> bool {
        let (mut process, mut actor) = live_cleanup_peer(executable, home);
        process.send(&actor.begin_thread_absence_confirmation(cursor).unwrap());
        for _ in 0..MAXIMUM_THREAD_STATE_INDEX_PAGES + 4 {
            let frame = process.receive();
            match actor.accept(&frame) {
                Ok(AiCodexAppServerInbound::ThreadAbsenceScanContinue) => {
                    process.send(&actor.continue_thread_absence_confirmation().unwrap());
                }
                Ok(AiCodexAppServerInbound::ThreadAbsenceConfirmed) => return true,
                Ok(AiCodexAppServerInbound::ThreadAbsenceTargetPresent) => return false,
                Ok(_) => {}
                Err(_) => return false,
            }
        }
        panic!("absence scan did not converge within its bound");
    }

    /// Real-peer proof for cleanup that requires absence even after a delete
    /// acknowledgement: a thread that really ran a turn must not scan as absent,
    /// must scan as absent straight after an acknowledged delete, and a repeated
    /// delete must leave that proof intact. Reports only the error's code and class.
    fn live_cleanup_converges(executable: &str, home: &std::path::Path, thread_id: &str) {
        let cursor =
            crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", thread_id).unwrap();
        assert!(
            !live_absence_confirmed(executable, home, &cursor),
            "a thread that ran a turn scanned as absent, so the scan proves nothing"
        );
        let (mut process, mut actor) = live_cleanup_peer(executable, home);
        process.send(&actor.delete_thread(&cursor).unwrap());
        loop {
            match actor
                .accept(&process.receive())
                .expect("deleting a thread that exists should be acknowledged")
            {
                AiCodexAppServerInbound::Response {
                    method: "thread/delete",
                    ..
                } => break,
                _ => continue,
            }
        }
        drop(process);
        assert!(
            live_absence_confirmed(executable, home, &cursor),
            "an acknowledged delete did not scan as absent, so cleanup would never settle"
        );
        let (mut process, mut actor) = live_cleanup_peer(executable, home);
        process.send(&actor.delete_thread(&cursor).unwrap());
        let envelope = loop {
            let envelope: Value = serde_json::from_slice(&process.receive()).unwrap();
            if envelope.get("id").is_some() {
                break envelope;
            }
        };
        let class = envelope
            .pointer("/error/message")
            .and_then(Value::as_str)
            .map(|message| {
                message
                    .split(|character: char| !character.is_ascii_alphabetic())
                    .filter(|word| !word.is_empty())
                    .take(6)
                    .collect::<Vec<_>>()
                    .join(" ")
            });
        eprintln!(
            "repeated delete: code={:?} class={class:?}",
            envelope.pointer("/error/code")
        );
        drop(process);
        assert!(
            live_absence_confirmed(executable, home, &cursor),
            "a repeated delete disturbed the absence proof"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "requires the reviewed Codex CLI 0.148.0 binary and disposable configured home"]
    async fn live_codex_0148_unreachable_url_web_search_uses_strict_actor() {
        let executable = std::env::var("GRAPHQL_ORM_AI_CODEX_0148_BIN")
            .expect("set GRAPHQL_ORM_AI_CODEX_0148_BIN to the reviewed absolute binary path");
        assert!(PathBuf::from(&executable).is_absolute());
        let version = Command::new(&executable)
            .arg("--version")
            .env_clear()
            .output()
            .expect("reviewed Codex version should execute");
        assert!(version.status.success());
        assert_eq!(
            String::from_utf8(version.stdout)
                .expect("version should be UTF-8")
                .trim(),
            "codex-cli 0.148.0"
        );

        let configured_home = PathBuf::from(
            std::env::var_os("GRAPHQL_ORM_AI_CODEX_0148_HOME")
                .expect("set GRAPHQL_ORM_AI_CODEX_0148_HOME to a disposable configured home"),
        );
        let profile = AiCodexAppServerLaunchProfile::experimental_dynamic_tools_only_v1(
            AiCodexAppServerModelToolMode::Direct,
        )
        .expect("direct-tool live profile should validate")
        .with_web_search(true);
        let mut process =
            LiveCodexProcess::launch_with_profile(&executable, configured_home, profile);
        let mut actor =
            AiCodexAppServerProtocolActor::new(MAXIMUM_FRAME_BYTES).expect("actor should validate");
        process.send(
            &actor
                .initialize_with_dynamic_tools(
                    "graphql_orm_ai_live_test",
                    "GraphQL ORM AI live test",
                    "0.148.0",
                )
                .expect("initialize should encode"),
        );
        loop {
            match actor
                .accept(&process.receive())
                .expect("initialization frame should be strictly admitted")
            {
                AiCodexAppServerInbound::Response {
                    method: "initialize",
                    ..
                } => break,
                AiCodexAppServerInbound::RemoteControlDisabled => {}
                other => panic!("unexpected initialization frame: {other:?}"),
            }
        }
        process.send(
            &actor
                .initialized()
                .expect("initialized notification should encode"),
        );

        let bootstrap = bootstrap_instructions();
        let mut request = dynamic_model_request();
        request.model = "gpt-5.6-luna".to_owned();
        request.reasoning_effort = ModelReasoningEffort::XHigh;
        request.input = vec![ModelInputBlock::Text {
            text: std::env::var("GRAPHQL_ORM_AI_CODEX_0148_WEB_SEARCH_PROMPT").unwrap_or_else(
                |_| {
                    "Tell me about the public site https://host-that-does-not-exist.invalid/"
                        .to_owned()
                },
            ),
        }];
        request.builtin_tools = vec![ModelBuiltinTool::WebSearch {
            domains: ModelWebSearchDomainPolicy::PublicWeb,
        }];
        request.maximum_builtin_tool_calls = Some(8);
        request.maximum_output_tokens = Some(512);
        let input =
            AiCodexAppServerTurnInput::try_from_retained_dynamic_request(request, &bootstrap)
                .expect("retained web-search input should validate");
        process.send(
            &actor
                .start_persistent_empty_thread_with_web_search(
                    input.model(),
                    input.reasoning_effort(),
                    &bootstrap,
                    input.tools(),
                    input.web_search(),
                )
                .expect("persistent web-search thread should encode"),
        );
        let mut response_thread_id = None;
        let mut notification_thread_id = None;
        for _ in 0..8 {
            match actor
                .accept(&process.receive())
                .expect("thread frame should be admitted")
            {
                AiCodexAppServerInbound::Response {
                    method: "thread/start",
                    result,
                    ..
                } => {
                    response_thread_id = Some(
                        nested_reference(&result, "thread", "id")
                            .expect("response thread identity should validate")
                            .to_owned(),
                    );
                }
                AiCodexAppServerInbound::Notification { method, params }
                    if method == "thread/started" =>
                {
                    notification_thread_id = Some(
                        nested_reference(&params, "thread", "id")
                            .expect("notification thread identity should validate")
                            .to_owned(),
                    );
                }
                AiCodexAppServerInbound::RemoteControlDisabled => {}
                other => panic!("unexpected thread frame: {other:?}"),
            }
            if response_thread_id.is_some() && notification_thread_id.is_some() {
                break;
            }
        }
        assert_eq!(response_thread_id, notification_thread_id);
        let thread_id = response_thread_id.expect("both thread lifecycle frames should arrive");
        process.send(
            &actor
                .start_turn(&thread_id, &input)
                .expect("web-search turn should encode"),
        );

        let mut completed_searches = 0_u32;
        let mut turn_completed = false;
        for _ in 0..1_024 {
            let frame = process.receive();
            let envelope: Value =
                serde_json::from_slice(&frame).expect("web-search frame should remain valid JSON");
            let inbound = actor.accept(&frame).unwrap_or_else(|error| {
                let item = envelope.pointer("/params/item");
                let item_keys = item
                    .and_then(Value::as_object)
                    .map(|object| object.keys().cloned().collect::<Vec<_>>());
                let action = item.and_then(|item| item.get("action"));
                let action_keys = action
                    .and_then(Value::as_object)
                    .map(|object| object.keys().cloned().collect::<Vec<_>>());
                let action_url = action.and_then(|action| action.get("url"));
                let action_url_shape = action_url.map(|url| {
                    let parsed = url.as_str().and_then(|url| url::Url::parse(url).ok());
                    (
                        match url {
                            Value::Null => "null",
                            Value::String(_) => "string",
                            _ => "other",
                        },
                        url.as_str().map(str::len),
                        parsed.as_ref().map(url::Url::scheme).map(str::to_owned),
                    )
                });
                let result_shapes = item
                    .and_then(|item| item.get("results"))
                    .and_then(Value::as_array)
                    .map(|results| {
                        results
                            .iter()
                            .map(|result| {
                                (
                                    result.get("type").and_then(Value::as_str).map(str::to_owned),
                                    result
                                        .as_object()
                                        .map(|object| object.keys().cloned().collect::<Vec<_>>()),
                                )
                            })
                            .collect::<Vec<_>>()
                    });
                panic!(
                    "web-search frame was rejected: {error:?}; method={:?}; item_type={:?}; item_keys={item_keys:?}; action_type={:?}; action_keys={action_keys:?}; action_url_shape={action_url_shape:?}; query_bytes={:?}; result_shapes={result_shapes:?}; started_searches={}; maximum_searches={:?}",
                    envelope.get("method").and_then(Value::as_str),
                    item.and_then(|item| item.get("type")).and_then(Value::as_str),
                    action.and_then(|action| action.get("type")).and_then(Value::as_str),
                    item.and_then(|item| item.get("query")).and_then(Value::as_str).map(str::len),
                    actor.started_web_search_calls,
                    actor.active_web_search_maximum_calls,
                );
            });
            match inbound {
                AiCodexAppServerInbound::WebSearchLifecycle {
                    completed: true, ..
                } => completed_searches += 1,
                AiCodexAppServerInbound::Notification { ref method, .. }
                    if method == "turn/completed" =>
                {
                    turn_completed = true;
                    break;
                }
                AiCodexAppServerInbound::Response { .. }
                | AiCodexAppServerInbound::Notification { .. }
                | AiCodexAppServerInbound::WebSearchLifecycle { .. }
                | AiCodexAppServerInbound::ReasoningLifecycle { .. }
                | AiCodexAppServerInbound::RuntimeWarning => {}
                other => panic!("unexpected web-search frame: {other:?}"),
            }
        }
        assert!(turn_completed);
        assert!(completed_searches > 0);
    }
}
