use std::time::Duration;

use sha2::{Digest, Sha256};

use super::super::provider::rejected;
use super::AiGrokAcpRegistration;
use crate::{AiCapabilityDeliveryMode, AiProviderCapabilitySessionBinding, ProviderError};

impl AiGrokAcpRegistration {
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
}
