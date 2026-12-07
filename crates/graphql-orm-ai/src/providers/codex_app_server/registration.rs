use std::collections::BTreeMap;
use std::time::Duration;

use sha2::{Digest, Sha256};

use super::super::{
    AiCodexAppServerSupportedVersions, AiCodexAppServerVersionObservation,
    AiCodexAppServerVersionReadiness,
};
use super::constants::{
    AI_CODEX_APP_SERVER_PROTOCOL_V2, CODE_MODE_HOST_FEATURE, DYNAMIC_TOOLS_ONLY_DISABLED_FEATURES,
    MAXIMUM_BOOTSTRAP_INSTRUCTION_BLOCKS, MAXIMUM_BOOTSTRAP_INSTRUCTION_BYTES,
    MAXIMUM_CAPABILITY_SESSION_BINDINGS, MAXIMUM_PROCESSES, MAXIMUM_TIMEOUT, MAXIMUM_TURNS_PER_RUN,
    valid_identifier, valid_version,
};
#[cfg(doc)]
use super::protocol_actor::AiCodexAppServerProtocolActor;
#[cfg(doc)]
use crate::ModelRequest;
use crate::{
    AiProviderCapabilitySessionBinding, ModelReasoningEffort, ModelReasoningEffortProfile,
    ProviderCapabilities, ProviderError, ProviderKind,
};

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
    pub(super) blocks: Vec<String>,
    pub(super) fingerprint: String,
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

    pub(super) fn from_blocks(blocks: Vec<String>) -> Result<Self, ProviderError> {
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

    pub(super) fn joined(&self) -> Option<String> {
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

    pub(super) fn identity_label(self) -> &'static str {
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
    pub(super) provider_profile_id: String,
    pub(super) logical_model: String,
    pub(super) executable_sha256: String,
    pub(super) executable_version: String,
    pub(super) supported_versions: Option<AiCodexAppServerSupportedVersions>,
    pub(super) sandbox_profile: String,
    pub(super) protocol_version: String,
    pub(super) launch_profile: AiCodexAppServerLaunchProfile,
    pub(super) bootstrap_instructions: AiCodexAppServerBootstrapInstructions,
    pub(super) reasoning_effort_profile: Option<ModelReasoningEffortProfile>,
    pub(super) guarded_tool_result_source_delivery: bool,
    pub(super) resolved_entity_reference_delivery: Option<Duration>,
    pub(super) capability_session_bindings: BTreeMap<String, AiProviderCapabilitySessionBinding>,
    pub(super) identity: String,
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

    /// Opts this registration into a freshness-bounded resolved entity-reference write.
    ///
    /// Delivery requires a process implementation that uses
    /// [`AiCodexAppServerProtocolActor::write_dispatch_turn`]. The bound starts at
    /// reference resolution and includes process launch, resume and writer admission.
    /// Data delivered to a retained thread may remain there until thread deletion.
    /// This setting does not change the registration or session identity.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] if the bound is zero or
    /// greater than [`crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE`].
    pub fn with_resolved_entity_reference_delivery(
        mut self,
        maximum_age: Duration,
    ) -> Result<Self, ProviderError> {
        if maximum_age.is_zero() || maximum_age > crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE {
            return Err(ProviderError::InvalidConfiguration(
                "invalid Codex entity reference delivery age".to_owned(),
            ));
        }
        self.resolved_entity_reference_delivery = Some(maximum_age);
        Ok(self)
    }

    /// Returns the registration's resolved entity-reference delivery age, if enabled.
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

    pub(super) fn version_readiness(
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

    pub(super) fn admits_provider_session_fingerprint(&self, fingerprint: &str) -> bool {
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

    pub(super) fn admits_provider_session_effort(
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

    pub(super) fn owns_cleanup_namespace(
        &self,
        descriptor: &crate::AiProviderSessionDescriptor,
    ) -> bool {
        descriptor.provider_kind() == &ProviderKind::LocalHarness
            && descriptor.provider_profile_id() == self.provider_profile_id
    }

    pub(super) fn reasoning_effort_capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            reasoning_effort_profiles: self.reasoning_effort_profile.iter().cloned().collect(),
            ..ProviderCapabilities::default()
        }
    }
}

/// Resource limits for the run-scoped app-server pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiCodexAppServerRunLimits {
    pub(super) maximum_processes: usize,
    pub(super) maximum_processes_per_owner: usize,
    pub(super) maximum_turns_per_run: u32,
    pub(super) startup_timeout: Duration,
    pub(super) turn_timeout: Duration,
    pub(super) interrupt_timeout: Duration,
    pub(super) shutdown_timeout: Duration,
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

pub(super) fn registration_identity(registration: &AiCodexAppServerRegistration) -> String {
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
