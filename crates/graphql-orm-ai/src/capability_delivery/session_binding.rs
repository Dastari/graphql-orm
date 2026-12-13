//! Provider capability-session binding and the exact run fence.

use std::collections::BTreeSet;

use serde_json::json;
use uuid::Uuid;

use super::constants::AI_CAPABILITY_BROKER_VERSION;
use super::fingerprints::hash_json;
use super::limits::AiCapabilityDeliveryMode;
use crate::{AiError, AiRunId, AiSessionId, ModelReasoningEffort, ProviderKind};

/// Execution-relevant retained provider-session definition binding.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AiProviderCapabilitySessionBinding {
    /// Selected delivery mode.
    delivery_mode: AiCapabilityDeliveryMode,
    /// Canonical capability-index-set fingerprint for catalogue-derived
    /// modes; `None` for the fixed broker.
    capability_index_fingerprint: Option<String>,
    /// Stable fingerprints of frozen static bootstrap tools.
    static_bootstrap_tool_fingerprints: BTreeSet<String>,
    /// Reviewed provider projection algorithm version.
    provider_projection_version: String,
    /// Exact model.
    model: String,
    /// Exact reasoning effort, including `Unspecified`.
    reasoning_effort: ModelReasoningEffort,
    /// Persisted provider registration identity.
    registration_identity: String,
    /// Complete session-definition fingerprint.
    fingerprint: String,
}

impl AiProviderCapabilitySessionBinding {
    /// Creates one immutable provider-session binding.
    ///
    /// `EagerExact`, `ProviderDeferred` and `ClientDeferred` definitions are
    /// derived from the catalogue, so their binding includes
    /// `capability_index_fingerprint` and rotates when the catalogue changes.
    ///
    /// A `FixedBroker` binding covers the broker protocol version
    /// ([`AI_CAPABILITY_BROKER_VERSION`]), the static bootstrap surface, the
    /// delivery mode and the provider identity only. The supplied index
    /// fingerprint is validated and then dropped: it is neither stored nor
    /// hashed, so a schema or catalogue change keeps the retained session.
    /// Describe and execute remain authoritative: each revalidates the current
    /// index, schema, entry and policy fingerprints and refuses a drifted
    /// selection with the recoverable [`AI_CAPABILITY_STALE`](super::AI_CAPABILITY_STALE) outcome.
    ///
    /// # Errors
    ///
    /// Rejects missing, unbounded, or control-character-bearing values and more
    /// than 128 static bootstrap fingerprints. Provider-specific definition and
    /// byte limits still apply independently to the complete projected surface.
    pub fn new(
        delivery_mode: AiCapabilityDeliveryMode,
        capability_index_fingerprint: impl Into<String>,
        static_bootstrap_tool_fingerprints: BTreeSet<String>,
        provider_projection_version: impl Into<String>,
        model: impl Into<String>,
        reasoning_effort: ModelReasoningEffort,
        registration_identity: impl Into<String>,
    ) -> Result<Self, AiError> {
        let capability_index_fingerprint = capability_index_fingerprint.into();
        let provider_projection_version = provider_projection_version.into();
        let model = model.into();
        let registration_identity = registration_identity.into();
        for value in [provider_projection_version.as_str(), model.as_str()] {
            if value.is_empty() || value.len() > 512 || value.chars().any(char::is_control) {
                return Err(AiError::InvalidConfiguration(
                    "provider capability session binding is invalid".to_owned(),
                ));
            }
        }
        if !crate::valid_sha256(&capability_index_fingerprint)
            || !crate::valid_sha256(&registration_identity)
            || static_bootstrap_tool_fingerprints.len() > 128
            || static_bootstrap_tool_fingerprints
                .iter()
                .any(|value| !crate::valid_sha256(value))
        {
            return Err(AiError::InvalidConfiguration(
                "provider bootstrap tool binding is invalid".to_owned(),
            ));
        }
        let (capability_index_fingerprint, fingerprint) =
            if delivery_mode == AiCapabilityDeliveryMode::FixedBroker {
                let fingerprint = hash_json(&json!({
                    "version": 2,
                    "delivery_mode": delivery_mode,
                    "broker_version": AI_CAPABILITY_BROKER_VERSION,
                    "static_bootstrap_tool_fingerprints": static_bootstrap_tool_fingerprints,
                    "provider_projection_version": provider_projection_version,
                    "model": model,
                    "reasoning_effort": reasoning_effort,
                    "registration_identity": registration_identity,
                }));
                (None, fingerprint)
            } else {
                let fingerprint = hash_json(&json!({
                    "version": 1,
                    "delivery_mode": delivery_mode,
                    "capability_index_fingerprint": capability_index_fingerprint,
                    "static_bootstrap_tool_fingerprints": static_bootstrap_tool_fingerprints,
                    "provider_projection_version": provider_projection_version,
                    "model": model,
                    "reasoning_effort": reasoning_effort,
                    "registration_identity": registration_identity,
                }));
                (Some(capability_index_fingerprint), fingerprint)
            };
        Ok(Self {
            delivery_mode,
            capability_index_fingerprint,
            static_bootstrap_tool_fingerprints,
            provider_projection_version,
            model,
            reasoning_effort,
            registration_identity,
            fingerprint,
        })
    }

    /// Coordinator-selected delivery mode.
    pub const fn delivery_mode(&self) -> AiCapabilityDeliveryMode {
        self.delivery_mode
    }

    /// Exact canonical capability-index-set fingerprint bound into a
    /// catalogue-derived delivery mode.
    ///
    /// Returns `None` for [`AiCapabilityDeliveryMode::FixedBroker`], whose
    /// binding does not depend on the catalogue.
    pub fn capability_index_fingerprint(&self) -> Option<&str> {
        self.capability_index_fingerprint.as_deref()
    }

    /// Exact canonical capability-index-set fingerprint.
    ///
    /// This is the explicit multi-target name for
    /// [`Self::capability_index_fingerprint`].
    pub fn capability_index_set_fingerprint(&self) -> Option<&str> {
        self.capability_index_fingerprint.as_deref()
    }

    /// Exact frozen static bootstrap tool fingerprints.
    pub fn static_bootstrap_tool_fingerprints(&self) -> &BTreeSet<String> {
        &self.static_bootstrap_tool_fingerprints
    }

    /// Reviewed provider projection algorithm version.
    pub fn provider_projection_version(&self) -> &str {
        &self.provider_projection_version
    }

    /// Exact model bound into the retained session.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Exact reasoning effort bound into the retained session.
    pub const fn reasoning_effort(&self) -> ModelReasoningEffort {
        self.reasoning_effort
    }

    /// Immutable provider registration identity incorporated into this binding.
    pub fn registration_identity(&self) -> &str {
        &self.registration_identity
    }

    /// Complete immutable binding fingerprint.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
}

/// Exact run fence supplied when loading or executing one discovered entry.
#[derive(Clone, Debug)]
pub struct AiCapabilityRunBinding {
    /// Session identifier.
    pub session_id: AiSessionId,
    /// Run identifier.
    pub run_id: AiRunId,
    /// Exact attempt identifier.
    pub attempt_id: Uuid,
    /// Monotonic lease generation.
    pub lease_generation: i64,
    /// Provider family.
    pub provider_kind: ProviderKind,
    /// Exact provider capability-session fingerprint.
    pub provider_session_fingerprint: String,
}

impl AiCapabilityRunBinding {
    /// Builds one exact broker run fence from a renewed run lease.
    ///
    /// The provider capability-session binding supplies the fingerprint, so a
    /// delivery-mode, index, bootstrap-tool, projection, model, or reasoning
    /// change invalidates every loaded binding taken under the previous
    /// binding rather than silently reusing it.
    pub fn from_lease(
        lease: &crate::AiRunLease,
        provider_kind: ProviderKind,
        session_binding: &AiProviderCapabilitySessionBinding,
    ) -> Self {
        Self {
            session_id: lease.session_id(),
            run_id: lease.run_id(),
            attempt_id: lease.attempt_id(),
            lease_generation: lease.lease_generation(),
            provider_kind,
            provider_session_fingerprint: session_binding.fingerprint().to_owned(),
        }
    }
}
