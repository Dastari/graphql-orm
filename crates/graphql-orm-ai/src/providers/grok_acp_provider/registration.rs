//! Immutable deployment registration for the curated Grok ACP profile.

use std::time::Duration;

use sha2::{Digest, Sha256};

use super::provider::rejected;
use crate::{
    AiCapabilityDeliveryMode, AiProviderCapabilitySessionBinding, AiProviderSessionDescriptor,
    ModelContinuationMode, ModelInputBlock, ModelReasoningEffort, ModelReasoningEffortProfile,
    ModelRequest, ModelToolDefinition, ProviderError, ProviderKind,
};

const PROTOCOL: &str = "grok-acp-sdk-v1";

/// Immutable deployment registration for the curated SDK-broker Grok profile.
/// This configuration is not sandbox, login, budget or provider admission proof.
/// The trusted factory must attest all those launch properties before use.
#[derive(Clone)]
pub struct AiGrokAcpRegistration {
    profile_id: String,
    pub(super) model: String,
    usage_model: String,
    executable_sha256: String,
    executable_version: String,
    sandbox_profile: String,
    effort_profile: ModelReasoningEffortProfile,
    pub(super) effort: ModelReasoningEffort,
    bootstrap: String,
    pub(super) tools: Vec<ModelToolDefinition>,
    maximum_input_bytes: u64,
    maximum_output_tokens: u64,
    maximum_model_calls: u32,
    identity: String,
    retained_namespace: Option<String>,
    base_identity: String,
    capability_binding: Option<AiProviderCapabilitySessionBinding>,
    resolved_entity_reference_delivery: Option<Duration>,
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

    /// Admits one exact FixedBroker capability-session descriptor.
    ///
    /// # Errors
    /// Rejects delivery/model/effort/registration drift or any definition set
    /// different from the static broker surface frozen into this registration.
    pub fn with_capability_binding(
        mut self,
        binding: AiProviderCapabilitySessionBinding,
    ) -> Result<Self, ProviderError> {
        if binding.delivery_mode() != AiCapabilityDeliveryMode::FixedBroker
            || binding.model() != self.model
            || binding.reasoning_effort() != self.effort
            || binding.registration_identity() != self.identity
        {
            return Err(rejected());
        }
        let canonical_broker = crate::capability_broker_definitions();
        if !canonical_broker
            .iter()
            .all(|tool| self.tools.contains(tool))
        {
            return Err(rejected());
        }
        let static_tools = self
            .tools
            .iter()
            .filter(|tool| {
                !canonical_broker
                    .iter()
                    .any(|broker| broker.tool_id == tool.tool_id)
            })
            .collect::<Vec<_>>();
        if self.tools.len() != canonical_broker.len() + static_tools.len()
            || static_tools.len() != binding.static_bootstrap_tool_fingerprints().len()
            || static_tools
                .iter()
                .map(|tool| tool.fingerprint.clone())
                .collect::<std::collections::BTreeSet<_>>()
                != *binding.static_bootstrap_tool_fingerprints()
        {
            return Err(rejected());
        }
        self.capability_binding = Some(binding);
        Ok(self)
    }

    /// Freezes the provider's exact billing/model-usage alias. Changing it
    /// invalidates previously admitted capability-session bindings.
    ///
    /// # Errors
    /// Rejects empty, oversized or control-bearing aliases.
    pub fn with_usage_model(mut self, model: String) -> Result<Self, ProviderError> {
        if model.is_empty() || model.len() > 200 || model.chars().any(char::is_control) {
            return Err(ProviderError::InvalidRequest);
        }
        if model == self.usage_model {
            return Ok(self);
        }
        self.usage_model = model;
        self.refresh_identity();
        self.capability_binding = None;
        Ok(self)
    }

    /// Opts this registration in to receiving what entity references
    /// resolved to. Off by default: without this call the Grok process is
    /// sent the unavailable marker for every reference, whatever the
    /// deployment's [`crate::AiEntityReferenceRegistry`] resolves.
    ///
    /// `maximum_age` bounds the time from the start of resolution to the
    /// moment the one `session/prompt` write that carries the data may
    /// begin. It covers the host hook, launch admission, process launch,
    /// session resume and frame encoding. A prompt whose resolution is older
    /// than that when its write would start is sent with markers instead. A
    /// write that has started may complete; one still in progress when the
    /// bound passes is stopped, the turn fails, the process's writer is
    /// disabled for good and the process tree is killed, so no remainder of
    /// the frame is delivered.
    ///
    /// Opting in is a disclosure decision the crate cannot check. Grok
    /// keeps the session, including reference data a prompt sent, in its
    /// retained session files until the session is deleted. The setting is
    /// not part of the registration identity or any session fingerprint.
    ///
    /// # Errors
    /// Rejects a zero age or one above
    /// [`crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE`].
    pub fn with_resolved_entity_reference_delivery(
        mut self,
        maximum_age: Duration,
    ) -> Result<Self, ProviderError> {
        if maximum_age.is_zero() || maximum_age > crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE {
            return Err(ProviderError::InvalidRequest);
        }
        self.resolved_entity_reference_delivery = Some(maximum_age);
        Ok(self)
    }

    /// The freshness bound of resolved entity-reference delivery, or `None`
    /// when the registration has not opted in and receives markers only.
    pub const fn resolved_entity_reference_delivery(&self) -> Option<Duration> {
        self.resolved_entity_reference_delivery
    }

    /// Binds retained storage to a host-verified stable path/account namespace.
    /// Changing models or effort must not change this value; changing storage or
    /// login identity must. Admission is disabled until a namespace is supplied.
    ///
    /// # Errors
    /// Rejects values other than a canonical SHA-256 digest.
    pub fn with_retained_namespace(mut self, namespace: String) -> Result<Self, ProviderError> {
        if !crate::valid_sha256(&namespace) {
            return Err(ProviderError::InvalidRequest);
        }
        if self.retained_namespace.as_ref() != Some(&namespace) {
            self.retained_namespace = Some(namespace);
            self.refresh_identity();
            self.capability_binding = None;
        }
        Ok(self)
    }

    fn refresh_identity(&mut self) {
        self.identity = hex::encode(Sha256::digest(format!(
            "{}\0{}\0{}",
            self.base_identity,
            self.usage_model,
            self.retained_namespace.as_deref().unwrap_or_default()
        )));
    }

    /// Host-verified stable retained storage/account namespace, if admitted.
    pub fn retained_namespace(&self) -> Option<&str> {
        self.retained_namespace.as_deref()
    }

    /// Cursor kind binding opaque native IDs to their retained storage namespace.
    pub fn cursor_kind(&self) -> String {
        format!(
            "grok.acp.session.v1.{}",
            self.retained_namespace.as_deref().unwrap_or("unbound")
        )
    }

    /// Exact provider-reported model usage alias frozen by registration.
    pub fn usage_model(&self) -> &str {
        &self.usage_model
    }

    /// Raw registration fingerprint for the selected effort, before binding.
    ///
    /// # Errors
    /// Rejects an effort different from this immutable registration.
    pub fn provider_session_fingerprint(
        &self,
        effort: ModelReasoningEffort,
    ) -> Result<String, ProviderError> {
        if effort != self.effort {
            return Err(rejected());
        }
        Ok(self.identity.clone())
    }

    /// Stable launch identity before the capability-session overlay.
    pub fn identity(&self) -> &str {
        &self.identity
    }

    /// Final descriptor fingerprint; binding a capability overlay changes it.
    pub fn session_fingerprint(&self) -> &str {
        self.capability_binding
            .as_ref()
            .map_or(&self.identity, |b| b.fingerprint())
    }

    /// Stable provider profile; retained cleanup uses this namespace.
    pub fn provider_profile_id(&self) -> &str {
        &self.profile_id
    }

    /// Registered exact model.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Registered exact executable SHA-256.
    pub fn executable_sha256(&self) -> &str {
        &self.executable_sha256
    }

    /// Reviewed executable version.
    pub fn executable_version(&self) -> &str {
        &self.executable_version
    }

    /// Deployment's reviewed OS sandbox profile.
    pub fn sandbox_profile(&self) -> &str {
        &self.sandbox_profile
    }

    /// Frozen effort; no turn may mutate it.
    pub fn reasoning_effort(&self) -> ModelReasoningEffort {
        self.effort
    }

    /// Static host policy; never populated from model or user content.
    pub fn bootstrap(&self) -> &str {
        &self.bootstrap
    }

    /// Exact frozen broker definitions.
    pub fn tools(&self) -> &[ModelToolDefinition] {
        &self.tools
    }

    /// Protocol request byte bound; not a token estimate or billed-usage ceiling.
    pub fn maximum_input_bytes(&self) -> u64 {
        self.maximum_input_bytes
    }

    /// Maximum admitted requested output estimate; not a native sampler limit.
    pub fn maximum_output_tokens(&self) -> u64 {
        self.maximum_output_tokens
    }

    /// Hard sampler-round ceiling, including rounds hidden inside one prompt.
    pub fn maximum_model_calls(&self) -> u32 {
        self.maximum_model_calls
    }

    /// Versioned protocol identifier for the ordinary durable descriptor.
    pub fn protocol_version(&self) -> &'static str {
        PROTOCOL
    }

    pub(super) fn effort_profile(&self) -> &ModelReasoningEffortProfile {
        &self.effort_profile
    }

    pub(super) fn matches(&self, descriptor: &AiProviderSessionDescriptor) -> bool {
        descriptor.provider_kind() == &ProviderKind::LocalHarness
            && descriptor.provider_profile_id() == self.profile_id
            && descriptor.provider_model() == self.model
            && descriptor.protocol_version() == PROTOCOL
            && descriptor.registration_fingerprint() == self.session_fingerprint()
    }

    pub(super) fn validate_request(&self, request: &ModelRequest) -> Result<(), ProviderError> {
        request.validate()?;
        if request.model != self.model
            || request.reasoning_effort != self.effort
            || request.tools != self.tools
            || !request.instructions.is_empty()
            || request.continuation_mode != ModelContinuationMode::ProviderRetained
            || (request.continuation.is_some() && request.native_approved_outcome_hash().is_none())
            || !request.builtin_tools.is_empty()
            || request.output_schema.is_some()
            || request.maximum_builtin_tool_calls.is_some()
            || request.reasoning_summary != crate::ModelReasoningSummaryRequest::Disabled
            || request
                .maximum_output_tokens
                .is_none_or(|n| n == 0 || n > self.maximum_output_tokens)
            || request.input.is_empty()
            || request.input.iter().any(|b| {
                !matches!(
                    b,
                    ModelInputBlock::Text { .. } | ModelInputBlock::Json { .. }
                )
            })
            || request.conservative_egress_bytes() > self.maximum_input_bytes
        {
            return Err(ProviderError::Unsupported);
        }
        Ok(())
    }
}
