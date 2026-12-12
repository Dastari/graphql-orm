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
pub(crate) mod tests;
#[cfg(test)]
mod tests_cleanup;
#[cfg(test)]
mod tests_item_timing;
#[cfg(test)]
mod tests_live;
#[cfg(test)]
mod tests_native_controls;
#[cfg(test)]
mod tests_protocol_dynamic_tools;
#[cfg(test)]
mod tests_protocol_lifecycle;
#[cfg(test)]
mod tests_protocol_notifications;
#[cfg(test)]
mod tests_protocol_threads;
#[cfg(test)]
mod tests_protocol_writer;
#[cfg(test)]
mod tests_provider;
#[cfg(test)]
mod tests_read_state;
#[cfg(test)]
mod tests_registration;
#[cfg(test)]
mod tests_run_pool;
#[cfg(test)]
mod tests_run_pool_lifecycle;
#[cfg(test)]
mod tests_schema_projection;
#[cfg(test)]
mod tests_version_readiness;
#[cfg(test)]
mod tests_web_search;
