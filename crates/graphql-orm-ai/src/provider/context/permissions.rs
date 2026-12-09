#[cfg(any(
    feature = "provider-anthropic-core",
    feature = "provider-ollama-core",
    feature = "provider-openai-compatible-core",
    feature = "provider-chat-completions-core"
))]
use crate::AiEgressCapability;
use crate::provider::{ModelRequest, ProviderError, ProviderKind};

#[cfg(any(
    feature = "provider-openai-core",
    feature = "provider-xai-core",
    feature = "provider-openai-compatible-core"
))]
use super::AI_EGRESS_RETENTION_PROVIDER_RESPONSE;
use super::ProviderRequestContext;

impl ProviderRequestContext {
    /// Proves that every authorized transfer for this request is bound to one
    /// exact deployment-owned provider profile.
    ///
    /// Stateful or locally registered adapters must call this in addition to
    /// [`Self::validate_request`] before selecting an executable, endpoint, or
    /// retained provider resource. This prevents an authorization decision for
    /// one profile from being replayed through another profile that happens to
    /// share a provider kind and model name.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::EgressDenied`] when the profile identifier is
    /// malformed, no transfer exists, or any authorized transfer is bound to a
    /// different provider kind, model, or profile.
    pub fn validate_provider_profile(
        &self,
        provider_kind: &ProviderKind,
        request: &ModelRequest,
        provider_profile_id: &str,
    ) -> Result<(), ProviderError> {
        if provider_profile_id.trim().is_empty()
            || provider_profile_id.len() > 512
            || provider_profile_id
                .bytes()
                .any(|byte| byte.is_ascii_control())
            || self.transfers.is_empty()
            || self.transfers.iter().any(|transfer| {
                transfer.manifest.provider_kind != provider_kind.as_str()
                    || transfer.manifest.model != request.model
                    || transfer.manifest.provider_profile_id != provider_profile_id
                    || transfer.manifest.stable_hash() != transfer.proof.manifest_hash()
            })
        {
            return Err(ProviderError::EgressDenied);
        }
        Ok(())
    }

    #[cfg(any(
        feature = "provider-openai-core",
        feature = "provider-xai-core",
        feature = "provider-openai-compatible-core"
    ))]
    pub(crate) fn permits_retained_response(
        &self,
        provider_kind: &ProviderKind,
        request: &ModelRequest,
    ) -> bool {
        let mut matched = false;
        for transfer in &self.transfers {
            if transfer.manifest.provider_kind == provider_kind.as_str()
                && transfer.manifest.model == request.model
            {
                matched = true;
                if transfer.manifest.retention != AI_EGRESS_RETENTION_PROVIDER_RESPONSE {
                    return false;
                }
            }
        }
        matched
    }

    #[cfg(feature = "provider-openai-core")]
    pub(crate) fn permits_background_response(
        &self,
        provider_kind: &ProviderKind,
        request: &ModelRequest,
        provider_profile_id: &str,
    ) -> bool {
        !self.transfers.is_empty()
            && self.transfers.iter().all(|transfer| {
                transfer.manifest.provider_kind == provider_kind.as_str()
                    && transfer.manifest.provider_profile_id == provider_profile_id
                    && transfer.manifest.model == request.model
                    && transfer.manifest.retention == AI_EGRESS_RETENTION_PROVIDER_RESPONSE
                    && transfer.manifest.stable_hash() == transfer.proof.manifest_hash()
            })
    }

    /// Whether every model/tool transfer for this provider and model names
    /// `destination`, with at least one model-inference transfer.
    #[cfg(any(feature = "provider-anthropic-core", feature = "provider-ollama-core"))]
    pub(crate) fn permits_destination(
        &self,
        provider_kind: &ProviderKind,
        request: &ModelRequest,
        destination: &str,
    ) -> bool {
        let mut inference_matched = false;
        for transfer in &self.transfers {
            if transfer.manifest.provider_kind == provider_kind.as_str()
                && transfer.manifest.model == request.model
            {
                if transfer.manifest.destination != destination {
                    return false;
                }
                inference_matched |=
                    transfer.manifest.capability == AiEgressCapability::ModelInference;
            }
        }
        inference_matched
    }

    #[cfg(any(
        feature = "provider-openai-compatible-core",
        feature = "provider-chat-completions-core"
    ))]
    pub(crate) fn permits_profile_destination_retention(
        &self,
        provider_kind: &ProviderKind,
        request: &ModelRequest,
        profile_id: &str,
        destination: &str,
        retention: &str,
    ) -> bool {
        let mut inference_matched = false;
        for transfer in &self.transfers {
            if transfer.manifest.provider_kind == provider_kind.as_str()
                && transfer.manifest.model == request.model
            {
                if transfer.manifest.provider_profile_id != profile_id
                    || transfer.manifest.destination != destination
                    || transfer.manifest.retention != retention
                {
                    return false;
                }
                inference_matched |=
                    transfer.manifest.capability == AiEgressCapability::ModelInference;
            }
        }
        inference_matched
    }
}
