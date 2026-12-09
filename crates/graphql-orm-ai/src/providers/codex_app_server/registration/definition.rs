use std::collections::BTreeMap;
use std::time::Duration;

use super::super::super::{
    AiCodexAppServerSupportedVersions, AiCodexAppServerVersionObservation,
    AiCodexAppServerVersionReadiness,
};
use super::super::constants::{
    AI_CODEX_APP_SERVER_PROTOCOL_V2, MAXIMUM_CAPABILITY_SESSION_BINDINGS, valid_identifier,
    valid_version,
};
#[cfg(doc)]
use super::super::protocol_actor::AiCodexAppServerProtocolActor;
use super::bootstrap::AiCodexAppServerBootstrapInstructions;
use super::identity::registration_identity;
use super::launch_profile::AiCodexAppServerLaunchProfile;
use crate::{AiProviderCapabilitySessionBinding, ModelReasoningEffortProfile, ProviderError};

/// Immutable, content-free identity of one reviewed Codex app-server
/// installation and provider profile.
///
/// A process factory must map this value to one fixed executable, argument
/// vector, cleared environment, working directory, and external sandbox. The
/// model and request cannot select any of those values. Construction proves
/// syntactic validity only; it is not executable-integrity or sandbox evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiCodexAppServerRegistration {
    pub(in crate::providers::codex_app_server) provider_profile_id: String,
    pub(in crate::providers::codex_app_server) logical_model: String,
    pub(in crate::providers::codex_app_server) executable_sha256: String,
    pub(in crate::providers::codex_app_server) executable_version: String,
    pub(in crate::providers::codex_app_server) supported_versions:
        Option<AiCodexAppServerSupportedVersions>,
    pub(in crate::providers::codex_app_server) sandbox_profile: String,
    pub(in crate::providers::codex_app_server) protocol_version: String,
    pub(in crate::providers::codex_app_server) launch_profile: AiCodexAppServerLaunchProfile,
    pub(in crate::providers::codex_app_server) bootstrap_instructions:
        AiCodexAppServerBootstrapInstructions,
    pub(in crate::providers::codex_app_server) reasoning_effort_profile:
        Option<ModelReasoningEffortProfile>,
    pub(in crate::providers::codex_app_server) guarded_tool_result_source_delivery: bool,
    pub(in crate::providers::codex_app_server) resolved_entity_reference_delivery: Option<Duration>,
    pub(in crate::providers::codex_app_server) capability_session_bindings:
        BTreeMap<String, AiProviderCapabilitySessionBinding>,
    pub(in crate::providers::codex_app_server) identity: String,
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

    pub(in crate::providers::codex_app_server) fn version_readiness(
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
}
