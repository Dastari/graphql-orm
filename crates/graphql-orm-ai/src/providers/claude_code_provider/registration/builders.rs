use std::time::Duration;

use super::super::retained::AiClaudeCodeRetainedSessions;
use super::super::version_readiness::AiClaudeCodeSupportedVersions;
use super::AiClaudeCodeRegistration;
use crate::{
    AiCapabilityDeliveryMode, AiHarnessInstanceId, AiProviderCapabilitySessionBinding,
    ProviderError,
};

impl AiClaudeCodeRegistration {
    /// Freezes the provider's exact `result.modelUsage` billing/model key if it
    /// differs from the CLI `--model` alias.
    ///
    /// # Errors
    ///
    /// Rejects empty, oversized, or control-bearing model identifiers.
    pub fn with_usage_model(mut self, model: String) -> Result<Self, ProviderError> {
        if model.trim().is_empty() || model.len() > 200 || model.chars().any(char::is_control) {
            return Err(ProviderError::InvalidRequest);
        }
        if model == self.usage_model {
            return Ok(self);
        }
        self.usage_model = model;
        self.refresh_identity();
        Ok(self)
    }

    /// Declares an exact `major.minor.patch` release allow-list that fresh
    /// factory executable evidence must satisfy before every launch.
    ///
    /// # Errors
    ///
    /// Rejects an allow-list that does not contain this registration's frozen
    /// `executable_version`.
    pub fn with_supported_versions(
        mut self,
        versions: AiClaudeCodeSupportedVersions,
    ) -> Result<Self, ProviderError> {
        if !versions.contains(&self.executable_version) {
            return Err(ProviderError::InvalidConfiguration(
                "Claude Code registration version is outside supported versions".to_owned(),
            ));
        }
        self.supported_versions = Some(versions);
        self.refresh_identity();
        Ok(self)
    }

    /// Binds an isolated harness instance identifier recorded alongside usage
    /// attribution (`AiUsageRecordingDetails::provider_instance_id`).
    #[must_use]
    pub fn with_provider_instance_id(mut self, instance_id: AiHarnessInstanceId) -> Self {
        self.provider_instance_id = Some(instance_id);
        self.refresh_identity();
        self
    }

    /// Opts this registration in to keeping Claude Code sessions between runs.
    ///
    /// Every turn of the registration then belongs to a retained session:
    /// the first launch passes `--session-id <uuid>`, later ones
    /// `--resume <uuid>`, and a request without an open provider session is
    /// refused. The factory must implement
    /// [`super::super::AiClaudeCodeProcessFactory::launch_retained`] and
    /// [`super::super::AiClaudeCodeProcessFactory::admits_retained_sessions`].
    /// Register a separate profile to keep offering run-scoped turns.
    ///
    /// Changes [`Self::identity`] and drops any capability binding.
    #[must_use]
    pub fn with_retained_sessions(mut self, retained: AiClaudeCodeRetainedSessions) -> Self {
        self.retained_sessions = Some(retained);
        self.refresh_identity();
        self
    }

    /// Admits one exact fixed-broker capability-session descriptor.
    ///
    /// Call this last: every builder that changes [`Self::identity`] drops the
    /// binding.
    ///
    /// # Errors
    ///
    /// Rejects a registration without retained sessions, any drift in delivery
    /// mode, model, effort or registration identity, and a tool set other than
    /// the one frozen into this registration.
    pub fn with_capability_binding(
        mut self,
        binding: AiProviderCapabilitySessionBinding,
    ) -> Result<Self, ProviderError> {
        if self.retained_sessions.is_none()
            || binding.delivery_mode() != AiCapabilityDeliveryMode::FixedBroker
            || binding.model() != self.model
            || binding.reasoning_effort() != self.effort
            || binding.registration_identity() != self.identity
        {
            return Err(ProviderError::Rejected);
        }
        let broker = crate::capability_broker_definitions();
        if !broker.iter().all(|tool| self.tools.contains(tool)) {
            return Err(ProviderError::Rejected);
        }
        let bootstrap = self
            .tools
            .iter()
            .filter(|tool| !broker.iter().any(|known| known.tool_id == tool.tool_id))
            .map(|tool| tool.fingerprint.clone())
            .collect::<Vec<_>>();
        let expected = binding.static_bootstrap_tool_fingerprints();
        if self.tools.len() != broker.len() + bootstrap.len()
            || bootstrap.len() != expected.len()
            || bootstrap
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
                != *expected
        {
            return Err(ProviderError::Rejected);
        }
        self.capability_binding = Some(binding);
        Ok(self)
    }

    /// Opts this registration in to receiving what entity references resolved
    /// to for one prompt dispatch. Off by default: without this call the
    /// Claude Code process receives the unavailable marker for every reference.
    ///
    /// `maximum_age` bounds the time from the start of resolution to the
    /// moment the one `user` frame write carrying resolved data may begin and
    /// finish flushing. If expired before the write starts, the
    /// unavailable-marker frame is sent instead. If expired during the write
    /// (including a single blocking poll that completes after expiry), the
    /// write is treated as abandoned, the transport fence is permanently
    /// poisoned (refusing even `interrupt`), the turn fails, and the process
    /// tree is killed.
    ///
    /// Opting in is a disclosure decision the crate cannot check on its own,
    /// and neither the opt-in nor `maximum_age` is part of the registration
    /// [`Self::identity`] or any session fingerprint (matching
    /// `AiGrokAcpRegistration::with_resolved_entity_reference_delivery`). Do
    /// not treat [`Self::identity`] alone as admission proof for resolved
    /// entity-reference data.
    ///
    /// With [`Self::with_retained_sessions`], Claude Code also writes the
    /// resolved data into the session's transcript, where it stays until the
    /// session is deleted.
    ///
    /// # Errors
    ///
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
}
