//! Plan identity, egress requirement and exact-binding accessors.

#[cfg(feature = "provider-openai-core")]
use crate::{AiBudgetReservationRequest, AiEgressManifest, ModelRequest, ProviderKind};
use crate::{AiEgressCapability, AiError, AiProviderCallPlan, AiProviderEgressRequirement};

impl AiProviderCallPlan {
    /// The chain reference of this plan's continuation and input, as the
    /// provider executor records it and an [`crate::AiAgentLoopGuard`]
    /// expects it.
    pub fn continuation_chain_reference(&self) -> Option<String> {
        self.request
            .continuation
            .as_ref()
            .and_then(|continuation| continuation.chain_reference(&self.request.input))
    }

    /// Whether this continuation was admitted against the per-turn share of a
    /// retained tool surface frozen at session registration.
    ///
    /// True only when the budget input-token estimate is below the whole sealed
    /// model-inference figure but covers that figure minus
    /// [`ModelRequest::conservative_provider_tool_surface_tokens`](crate::ModelRequest::conservative_provider_tool_surface_tokens). Such a plan
    /// can execute only through
    /// [`AiProviderCallExecutor::execute_with_provider_session`](crate::AiProviderCallExecutor::execute_with_provider_session) with a provider
    /// whose [`crate::AiProvider::freezes_session_tool_surface`] is true; every
    /// other path refuses it with [`AiError::PreTransportBudgetDenied`] before
    /// reserving budget. The sealed manifest still authorizes the whole figure.
    pub fn admitted_on_frozen_tool_surface_share(&self) -> bool {
        self.frozen_tool_surface_admission
    }

    /// Returns the content-free final request requirement that was sealed into
    /// the model-inference manifest before any authorization occurs.
    ///
    /// # Errors
    ///
    /// Returns a local error if the retained request can no longer be
    /// projected exactly. An executor must treat this as unstarted.
    pub fn egress_requirement(&self) -> Result<AiProviderEgressRequirement, AiError> {
        let bytes = self
            .request
            .conservative_provider_egress_bytes(&self.provider_kind)
            .map_err(|_| AiError::InvalidInput("invalid provider call projection".to_owned()))?;
        let tokens = self
            .request
            .conservative_provider_egress_tokens(&self.provider_kind)
            .map_err(|_| AiError::InvalidInput("invalid provider call projection".to_owned()))?;
        let classifications = self
            .transfers
            .iter()
            .flat_map(|manifest| manifest.sources.iter().map(|source| source.classification))
            .collect();
        let source_references = self
            .transfers
            .iter()
            .flat_map(|manifest| {
                manifest
                    .sources
                    .iter()
                    .map(|source| (source.kind.clone(), source.reference.clone()))
            })
            .collect();
        Ok(AiProviderEgressRequirement {
            bytes,
            tokens,
            classifications,
            source_references,
        })
    }

    /// Exact application scope bound into the atomic budget request and every
    /// egress manifest for this turn.
    pub fn scope(&self) -> &crate::AiScope {
        &self.budget.scope
    }

    /// Server-authored audit correlation reference for this turn.
    pub fn correlation_id(&self) -> &str {
        &self.correlation_id
    }

    /// Provider profile of the plan's one inference manifest. Together with
    /// the provider kind it names the adapter that must receive this call.
    pub(crate) fn provider_profile_id(&self) -> &str {
        self.transfers
            .iter()
            .find(|manifest| manifest.capability == AiEgressCapability::ModelInference)
            .map_or("", |manifest| manifest.provider_profile_id.as_str())
    }

    pub(crate) fn matches_provider_session_descriptor(
        &self,
        descriptor: &crate::AiProviderSessionDescriptor,
    ) -> bool {
        descriptor.provider_kind() == &self.provider_kind
            && descriptor.provider_model() == self.request.model
            && self.transfers.iter().any(|manifest| {
                manifest.capability == AiEgressCapability::ModelInference
                    && manifest.provider_profile_id == descriptor.provider_profile_id()
                    && manifest.provider_kind == self.provider_kind.as_str()
                    && manifest.model == self.request.model
            })
    }

    #[cfg(feature = "provider-openai-core")]
    pub(crate) fn provider_kind_ref(&self) -> &ProviderKind {
        &self.provider_kind
    }

    #[cfg(feature = "provider-openai-core")]
    pub(crate) fn request_ref(&self) -> &ModelRequest {
        &self.request
    }

    #[cfg(feature = "provider-openai-core")]
    pub(crate) fn budget_request(&self) -> &AiBudgetReservationRequest {
        &self.budget
    }

    #[cfg(feature = "provider-openai-core")]
    pub(crate) fn transfers(&self) -> &[AiEgressManifest] {
        &self.transfers
    }

    /// Returns whether this turn exposes at least one validated application
    /// tool definition.
    pub fn has_application_tools(&self) -> bool {
        !self.request.tools.is_empty()
    }

    pub(crate) fn offered_tools(&self) -> &[crate::ModelToolDefinition] {
        &self.request.tools
    }
}
