//! Call bounds, audit context, result-egress routing and durable call state.
use super::*;

/// Deployment-owned hard limits for one durable application-tool call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiApplicationToolCallLimits {
    pub(super) maximum_argument_bytes: usize,
    pub(super) maximum_model_output_bytes: usize,
    pub(super) maximum_provider_turns: u32,
    pub(super) maximum_calls_per_turn: usize,
    pub(super) maximum_principal_age: Duration,
    pub(super) maximum_execution_time: Duration,
}

impl AiApplicationToolCallLimits {
    /// Creates validated tool-call bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for zero/oversized content,
    /// turn limits outside `1..=1_024`, call limits outside `1..=1_024`, or a
    /// non-positive principal freshness/execution window.
    pub fn new(
        maximum_argument_bytes: usize,
        maximum_model_output_bytes: usize,
        maximum_provider_turns: u32,
        maximum_calls_per_turn: usize,
        maximum_principal_age: Duration,
        maximum_execution_time: Duration,
    ) -> Result<Self, AiError> {
        const MAXIMUM_BYTES: usize = 64 * 1024 * 1024;
        if maximum_argument_bytes == 0
            || maximum_argument_bytes > MAXIMUM_BYTES
            || maximum_model_output_bytes == 0
            || maximum_model_output_bytes > MAXIMUM_BYTES
            || !(1..=1_024).contains(&maximum_provider_turns)
            || !(1..=1_024).contains(&maximum_calls_per_turn)
            || !maximum_principal_age.is_positive()
            || !maximum_execution_time.is_positive()
        {
            return Err(AiError::InvalidConfiguration(
                "invalid application-tool call limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_argument_bytes,
            maximum_model_output_bytes,
            maximum_provider_turns,
            maximum_calls_per_turn,
            maximum_principal_age,
            maximum_execution_time,
        })
    }
}

/// Server-authored position and audit context for one provider tool call.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiApplicationToolCallContext {
    pub(crate) provider_turn_index: u32,
    pub(crate) tool_call_index: usize,
    pub(crate) scope: AiScope,
    pub(crate) correlation_id: String,
    pub(crate) causation_id: String,
    pub(crate) delegation_reference: Option<String>,
}

impl AiApplicationToolCallContext {
    /// Creates a validated call context.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for an empty scope or malformed,
    /// empty, or oversized audit identifiers.
    pub fn new(
        provider_turn_index: u32,
        tool_call_index: usize,
        scope: AiScope,
        correlation_id: impl Into<String>,
        causation_id: impl Into<String>,
    ) -> Result<Self, AiError> {
        let correlation_id = correlation_id.into();
        let causation_id = causation_id.into();
        if !crate::domain::scope_within_persistence_bounds(&scope)
            || !valid_audit_reference(&correlation_id)
            || !valid_audit_reference(&causation_id)
        {
            return Err(AiError::InvalidInput(
                "invalid application-tool call context".to_owned(),
            ));
        }
        Ok(Self {
            provider_turn_index,
            tool_call_index,
            scope,
            correlation_id,
            causation_id,
            delegation_reference: None,
        })
    }

    /// Adds a safe delegation/grant reference; never a bearer credential.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for an empty, control-containing, or
    /// oversized reference.
    pub fn with_delegation_reference(
        mut self,
        delegation_reference: impl Into<String>,
    ) -> Result<Self, AiError> {
        let delegation_reference = delegation_reference.into();
        if !valid_audit_reference(&delegation_reference) {
            return Err(AiError::InvalidInput(
                "invalid delegation reference".to_owned(),
            ));
        }
        self.delegation_reference = Some(delegation_reference);
        Ok(self)
    }
}

/// Deployment/scope-selected destination metadata for tool-result egress.
///
/// Provider kind and model are derived from the completed provider turn and
/// cannot be supplied here. The service also derives exact source,
/// classification, byte count, session, run, and scope bindings.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiToolResultEgressRoute {
    pub(super) provider_profile_id: String,
    pub(super) destination: String,
    pub(super) destination_trust: AiDestinationTrust,
    pub(super) purpose: String,
    pub(super) retention: String,
    pub(super) policy_version: String,
    pub(super) residency: Option<String>,
    pub(super) consent_reference: Option<String>,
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

/// Durable outcome of one model-requested application query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiApplicationToolCallState {
    /// Resolver output passed static disclosure and exact result egress.
    Completed,
    /// Resolver/policy execution failed and a safe error was authorized for the model.
    ExecutionFailed,
    /// Exact result disclosure was denied and no output may reach the model.
    EgressDenied,
    /// Egress audit persistence failed, closing transport despite an allow decision.
    EgressAuditFailed,
}

impl AiApplicationToolCallState {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::ExecutionFailed => "execution_failed",
            Self::EgressDenied => "egress_denied",
            Self::EgressAuditFailed => "egress_audit_failed",
        }
    }
}
