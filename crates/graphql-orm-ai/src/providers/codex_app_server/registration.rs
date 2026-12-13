//! Immutable deployment registration and its identity fingerprint.

use std::collections::BTreeMap;
use std::time::Duration;

use sha2::{Digest, Sha256};

use super::super::{
    AiCodexAppServerSupportedVersions, AiCodexAppServerVersionObservation,
    AiCodexAppServerVersionReadiness,
};
use super::constants::{AI_CODEX_APP_SERVER_PROTOCOL_V2, MAXIMUM_CAPABILITY_SESSION_BINDINGS};
use super::launch_profile::{AiCodexAppServerBootstrapInstructions, AiCodexAppServerLaunchProfile};
use super::validation::{valid_identifier, valid_version};
use crate::{
    AiProviderCapabilitySessionBinding, ModelReasoningEffort, ModelReasoningEffortProfile,
    ProviderCapabilities, ProviderError, ProviderKind,
};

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
    pub(super) supported_versions: Option<AiCodexAppServerSupportedVersions>,
    sandbox_profile: String,
    protocol_version: String,
    launch_profile: AiCodexAppServerLaunchProfile,
    bootstrap_instructions: AiCodexAppServerBootstrapInstructions,
    reasoning_effort_profile: Option<ModelReasoningEffortProfile>,
    pub(super) guarded_tool_result_source_delivery: bool,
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
