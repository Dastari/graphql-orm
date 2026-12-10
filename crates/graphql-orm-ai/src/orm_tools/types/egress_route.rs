//! Destination egress route metadata for tool-result disclosure.

use crate::{
    AiDataSourceRef, AiDestinationTrust, AiEgressCapability, AiEgressManifest, AiError, AiRunLease,
    AiScope, AiSessionId,
};

use super::super::support::valid_audit_reference;

/// Deployment/scope-selected destination metadata for tool-result egress.
///
/// Provider kind and model are derived from the completed provider turn and
/// cannot be supplied here. The service also derives exact source,
/// classification, byte count, session, run, and scope bindings.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiToolResultEgressRoute {
    pub(in crate::orm_tools) provider_profile_id: String,
    pub(in crate::orm_tools) destination: String,
    pub(in crate::orm_tools) destination_trust: AiDestinationTrust,
    pub(in crate::orm_tools) purpose: String,
    pub(in crate::orm_tools) retention: String,
    pub(in crate::orm_tools) policy_version: String,
    pub(in crate::orm_tools) residency: Option<String>,
    pub(in crate::orm_tools) consent_reference: Option<String>,
}

impl AiToolResultEgressRoute {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn subscription_wait_manifest(
        &self,
        scope: AiScope,
        session_id: AiSessionId,
        run_id: crate::AiRunId,
        provider_kind: impl Into<String>,
        provider_model: impl Into<String>,
        source: AiDataSourceRef,
        estimated_bytes: u64,
    ) -> AiEgressManifest {
        AiEgressManifest {
            provider_profile_id: self.provider_profile_id.clone(),
            provider_kind: provider_kind.into(),
            model: provider_model.into(),
            destination: self.destination.clone(),
            destination_trust: self.destination_trust,
            capability: AiEgressCapability::ToolResult,
            scope,
            session_id: Some(session_id),
            run_id: Some(run_id),
            sources: vec![source],
            estimated_bytes,
            estimated_tokens: 0,
            attachment_count: 0,
            purpose: self.purpose.clone(),
            retention: self.retention.clone(),
            residency: self.residency.clone(),
            policy_version: self.policy_version.clone(),
            consent_reference: self.consent_reference.clone(),
        }
    }

    pub(crate) fn from_checkpoint_value(value: serde_json::Value) -> Result<Self, AiError> {
        let route: Self = serde_json::from_value(value).map_err(|_| AiError::PersistenceFailed)?;
        route.validate()?;
        Ok(route)
    }

    pub(crate) fn checkpoint_value(&self) -> serde_json::Value {
        serde_json::json!({
            "providerProfileId": self.provider_profile_id,
            "destination": self.destination,
            "destinationTrust": self.destination_trust,
            "purpose": self.purpose,
            "retention": self.retention,
            "policyVersion": self.policy_version,
            "residency": self.residency,
            "consentReference": self.consent_reference,
        })
    }

    pub(crate) fn matches_manifest(
        &self,
        manifest: &AiEgressManifest,
        lease: &AiRunLease,
        scope: &AiScope,
        provider_kind: &str,
        provider_model: &str,
    ) -> bool {
        manifest.provider_profile_id == self.provider_profile_id
            && manifest.provider_kind == provider_kind
            && manifest.model == provider_model
            && manifest.destination == self.destination
            && manifest.destination_trust == self.destination_trust
            && manifest.capability == AiEgressCapability::ToolResult
            && manifest.scope == *scope
            && manifest.session_id == Some(lease.session_id())
            && manifest.run_id == Some(lease.run_id())
            && manifest.purpose == self.purpose
            && manifest.retention == self.retention
            && manifest.residency == self.residency
            && manifest.policy_version == self.policy_version
            && manifest.consent_reference == self.consent_reference
    }

    /// Creates required server-owned destination metadata.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] when a required bounded value is
    /// empty or contains control characters.
    pub fn new(
        provider_profile_id: impl Into<String>,
        destination: impl Into<String>,
        destination_trust: AiDestinationTrust,
        purpose: impl Into<String>,
        retention: impl Into<String>,
        policy_version: impl Into<String>,
    ) -> Result<Self, AiError> {
        let route = Self {
            provider_profile_id: provider_profile_id.into(),
            destination: destination.into(),
            destination_trust,
            purpose: purpose.into(),
            retention: retention.into(),
            policy_version: policy_version.into(),
            residency: None,
            consent_reference: None,
        };
        route.validate()?;
        Ok(route)
    }

    /// Adds a bounded processing residency/region class.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for a malformed value.
    pub fn with_residency(mut self, residency: impl Into<String>) -> Result<Self, AiError> {
        self.residency = Some(residency.into());
        self.validate()?;
        Ok(self)
    }

    /// Adds a purpose-bound consent/grant reference.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for a malformed value.
    pub fn with_consent_reference(
        mut self,
        consent_reference: impl Into<String>,
    ) -> Result<Self, AiError> {
        self.consent_reference = Some(consent_reference.into());
        self.validate()?;
        Ok(self)
    }

    pub(crate) fn validate(&self) -> Result<(), AiError> {
        let required = [
            self.provider_profile_id.as_str(),
            self.destination.as_str(),
            self.purpose.as_str(),
            self.retention.as_str(),
            self.policy_version.as_str(),
        ];
        if required.iter().any(|value| !valid_audit_reference(value))
            || self
                .residency
                .as_deref()
                .is_some_and(|value| !valid_audit_reference(value))
            || self
                .consent_reference
                .as_deref()
                .is_some_and(|value| !valid_audit_reference(value))
        {
            return Err(AiError::InvalidInput(
                "invalid tool-result egress route".to_owned(),
            ));
        }
        Ok(())
    }
}
