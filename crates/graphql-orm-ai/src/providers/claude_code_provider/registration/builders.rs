use std::time::Duration;

use super::super::version_readiness::AiClaudeCodeSupportedVersions;
use super::AiClaudeCodeRegistration;
use crate::{AiHarnessInstanceId, ProviderError};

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
