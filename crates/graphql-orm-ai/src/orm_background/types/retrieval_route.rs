//! Logical retrieval route configuration for OpenAI background execution.

use crate::AiError;

/// Fixed logical OpenAI route used for current background-response retrieval.
///
/// The route contains no URL or credential. The native adapter remains fixed
/// to OpenAI's official Responses endpoint and resolves its registered secret
/// just in time. A retrieval claim must match both the logical profile and the
/// original audited destination before a current egress decision can be bound.
#[derive(Clone, PartialEq, Eq)]
pub struct AiOpenAiBackgroundRetrievalRoute {
    pub(in crate::orm_background) provider_profile_id: String,
    pub(in crate::orm_background) destination: String,
    pub(in crate::orm_background) residency: Option<String>,
    pub(in crate::orm_background) policy_version: String,
    pub(in crate::orm_background) consent_reference: Option<String>,
}

impl std::fmt::Debug for AiOpenAiBackgroundRetrievalRoute {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiOpenAiBackgroundRetrievalRoute")
            .field("provider_profile_id", &"[REDACTED]")
            .field("destination", &self.destination)
            .field("residency", &self.residency)
            .field("policy_version", &self.policy_version)
            .field("consent_reference", &"[REDACTED]")
            .finish()
    }
}

impl AiOpenAiBackgroundRetrievalRoute {
    /// Creates a fixed logical retrieval route.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for empty, oversized, or
    /// control-character profile, destination, or policy values.
    pub fn new(
        provider_profile_id: impl Into<String>,
        destination: impl Into<String>,
        policy_version: impl Into<String>,
    ) -> Result<Self, AiError> {
        let route = Self {
            provider_profile_id: provider_profile_id.into(),
            destination: destination.into(),
            residency: None,
            policy_version: policy_version.into(),
            consent_reference: None,
        };
        route.validate()?;
        Ok(route)
    }

    /// Adds a reviewed processing residency/region class.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for an empty, oversized, or
    /// control-character value.
    pub fn with_residency(mut self, residency: impl Into<String>) -> Result<Self, AiError> {
        self.residency = Some(residency.into());
        self.validate()?;
        Ok(self)
    }

    /// Adds a current purpose-bound consent/grant reference.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for an empty, oversized, or
    /// control-character value.
    pub fn with_consent_reference(
        mut self,
        consent_reference: impl Into<String>,
    ) -> Result<Self, AiError> {
        self.consent_reference = Some(consent_reference.into());
        self.validate()?;
        Ok(self)
    }

    fn validate(&self) -> Result<(), AiError> {
        let valid = |value: &str, maximum: usize| {
            !value.trim().is_empty()
                && value.len() <= maximum
                && !value.chars().any(char::is_control)
        };
        if !valid(&self.provider_profile_id, 200)
            || !valid(&self.destination, 1_024)
            || !valid(&self.policy_version, 256)
            || self
                .residency
                .as_deref()
                .is_some_and(|value| !valid(value, 256))
            || self
                .consent_reference
                .as_deref()
                .is_some_and(|value| !valid(value, 1_024))
        {
            return Err(AiError::InvalidConfiguration(
                "invalid OpenAI background retrieval route".to_owned(),
            ));
        }
        Ok(())
    }
}
