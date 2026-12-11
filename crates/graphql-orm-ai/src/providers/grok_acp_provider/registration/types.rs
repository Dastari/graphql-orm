use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::{
    AiProviderCapabilitySessionBinding, ModelReasoningEffort, ModelReasoningEffortProfile,
    ModelToolDefinition, ProviderError,
};

pub(super) const PROTOCOL: &str = "grok-acp-sdk-v1";

/// Immutable deployment registration for the curated SDK-broker Grok profile.
/// This configuration is not sandbox, login, budget or provider admission proof.
/// The trusted factory must attest all those launch properties before use.
#[derive(Clone)]
pub struct AiGrokAcpRegistration {
    pub(super) profile_id: String,
    pub(in crate::providers::grok_acp_provider) model: String,
    pub(super) usage_model: String,
    pub(super) executable_sha256: String,
    pub(super) executable_version: String,
    pub(super) sandbox_profile: String,
    pub(super) effort_profile: ModelReasoningEffortProfile,
    pub(in crate::providers::grok_acp_provider) effort: ModelReasoningEffort,
    pub(super) bootstrap: String,
    pub(in crate::providers::grok_acp_provider) tools: Vec<ModelToolDefinition>,
    pub(super) maximum_input_bytes: u64,
    pub(super) maximum_output_tokens: u64,
    pub(super) maximum_model_calls: u32,
    pub(super) identity: String,
    pub(super) retained_namespace: Option<String>,
    pub(super) base_identity: String,
    pub(super) capability_binding: Option<AiProviderCapabilitySessionBinding>,
    pub(super) resolved_entity_reference_delivery: Option<Duration>,
}

impl std::fmt::Debug for AiGrokAcpRegistration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiGrokAcpRegistration")
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

impl AiGrokAcpRegistration {
    /// Freezes the executable, sandbox, model, effort, static bootstrap, broker
    /// definitions, request admission bounds and native model-round limit.
    ///
    /// Output tokens bound the requested reservation estimate, not the native
    /// sampler or final usage. Full metered actual usage is reconciled by the
    /// existing budget service, including amounts exceeding the reservation.
    ///
    /// # Errors
    /// Rejects malformed identities, unsupported effort, unbounded token/round
    /// ceilings, oversized bootstrap and invalid/duplicate tool definitions.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        profile_id: String,
        model: String,
        executable_sha256: String,
        executable_version: String,
        sandbox_profile: String,
        effort_profile: ModelReasoningEffortProfile,
        effort: ModelReasoningEffort,
        bootstrap: String,
        tools: Vec<ModelToolDefinition>,
        maximum_input_bytes: u64,
        maximum_output_tokens: u64,
        maximum_model_calls: u32,
    ) -> Result<Self, ProviderError> {
        if [&profile_id, &model, &executable_version, &sandbox_profile]
            .iter()
            .any(|v| v.is_empty() || v.len() > 200 || v.chars().any(char::is_control))
            || !crate::valid_sha256(&executable_sha256)
            || effort_profile.model() != model
            || effort == ModelReasoningEffort::Unspecified
            || !effort_profile.supports(effort)
            || bootstrap.is_empty()
            || bootstrap.len() > 64 * 1024
            || !(1..=16 * 1024 * 1024).contains(&maximum_input_bytes)
            || !(1..=1_000_000).contains(&maximum_output_tokens)
            || !(1..=1_024).contains(&maximum_model_calls)
        {
            return Err(ProviderError::InvalidRequest);
        }
        crate::providers::grok_acp::AiGrokAcpSdkBroker::new(
            "validation".into(),
            "validation".into(),
            tools.clone(),
            64,
            16 * 1024 * 1024,
            64 * 1024 * 1024,
        )?;
        let canonical = serde_json::to_vec(&serde_json::json!({
            "protocol":PROTOCOL,"profile":profile_id,"model":model,"executable":executable_sha256,
            "version":executable_version,"sandbox":sandbox_profile,"effort":effort,"effort_profile":effort_profile,
            "bootstrap":bootstrap,"tools":tools,"input":maximum_input_bytes,
            "output":maximum_output_tokens,"rounds":maximum_model_calls,
        }))
        .map_err(|_| ProviderError::InvalidRequest)?;
        let identity = hex::encode(Sha256::digest(canonical));
        Ok(Self {
            profile_id,
            usage_model: model.clone(),
            model,
            executable_sha256,
            executable_version,
            sandbox_profile,
            effort_profile,
            effort,
            bootstrap,
            tools,
            maximum_input_bytes,
            maximum_output_tokens,
            maximum_model_calls,
            retained_namespace: None,
            base_identity: identity.clone(),
            identity,
            capability_binding: None,
            resolved_entity_reference_delivery: None,
        })
    }
}
