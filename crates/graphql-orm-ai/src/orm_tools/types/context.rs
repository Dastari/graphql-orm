//! Request-side limits and audit context for application tool calls.

use time::Duration;

use crate::{AiError, AiScope};

use super::super::support::valid_audit_reference;

/// Deployment-owned hard limits for one durable application-tool call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiApplicationToolCallLimits {
    pub(in crate::orm_tools) maximum_argument_bytes: usize,
    pub(in crate::orm_tools) maximum_model_output_bytes: usize,
    pub(in crate::orm_tools) maximum_provider_turns: u32,
    pub(in crate::orm_tools) maximum_calls_per_turn: usize,
    pub(in crate::orm_tools) maximum_principal_age: Duration,
    pub(in crate::orm_tools) maximum_execution_time: Duration,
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
