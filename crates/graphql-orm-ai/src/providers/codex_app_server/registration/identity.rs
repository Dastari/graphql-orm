use sha2::{Digest, Sha256};

use super::definition::AiCodexAppServerRegistration;
use crate::{ModelReasoningEffort, ProviderCapabilities, ProviderError, ProviderKind};

impl AiCodexAppServerRegistration {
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

    pub(in crate::providers::codex_app_server) fn admits_provider_session_fingerprint(
        &self,
        fingerprint: &str,
    ) -> bool {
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

    pub(in crate::providers::codex_app_server) fn admits_provider_session_effort(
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

    pub(in crate::providers::codex_app_server) fn owns_cleanup_namespace(
        &self,
        descriptor: &crate::AiProviderSessionDescriptor,
    ) -> bool {
        descriptor.provider_kind() == &ProviderKind::LocalHarness
            && descriptor.provider_profile_id() == self.provider_profile_id
    }

    pub(in crate::providers::codex_app_server) fn reasoning_effort_capabilities(
        &self,
    ) -> ProviderCapabilities {
        ProviderCapabilities {
            reasoning_effort_profiles: self.reasoning_effort_profile.iter().cloned().collect(),
            ..ProviderCapabilities::default()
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
