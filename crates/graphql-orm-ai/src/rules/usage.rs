use serde::{Deserialize, Serialize};

use super::resolution::AiAgentRuleResolution;
use crate::{AiBudgetAmounts, AiError};

/// Cumulative rule-budget usage bound into coordinator checkpoints.
///
/// Values are derived only from authoritative provider usage and exact durable
/// application-tool counts. They do not replace atomic budget reservations or
/// authoritative pricing settlement.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiRuleRunUsage {
    started_at_unix: Option<i64>,
    provider_calls: u64,
    steps: u64,
    output_tokens: u64,
    cost_microunits: u64,
    tool_units: u64,
    #[serde(default)]
    web_search_calls: u64,
    image_units: u64,
}

impl AiRuleRunUsage {
    /// Trusted first rule-evaluation time, when execution has started.
    pub const fn started_at_unix(self) -> Option<i64> {
        self.started_at_unix
    }

    /// Accepted provider-call count.
    pub const fn provider_calls(self) -> u64 {
        self.provider_calls
    }

    /// Accepted provider turns plus exact application-tool calls.
    pub const fn steps(self) -> u64 {
        self.steps
    }

    /// Authoritative cumulative output tokens.
    pub const fn output_tokens(self) -> u64 {
        self.output_tokens
    }

    /// Authoritative cumulative deployment-defined cost.
    pub const fn cost_microunits(self) -> u64 {
        self.cost_microunits
    }

    /// Authoritative cumulative provider/tool billing units.
    pub const fn tool_units(self) -> u64 {
        self.tool_units
    }

    /// Authoritative cumulative completed provider-hosted web searches.
    pub const fn web_search_calls(self) -> u64 {
        self.web_search_calls
    }

    /// Authoritative cumulative image billing units.
    pub const fn image_units(self) -> u64 {
        self.image_units
    }

    pub(crate) fn projected_provider_with_web_searches(
        self,
        estimated: AiBudgetAmounts,
        maximum_web_search_calls: u64,
        resolution: &AiAgentRuleResolution,
    ) -> Result<Self, AiError> {
        self.add_provider(estimated, resolution)?
            .add_web_searches(maximum_web_search_calls, resolution)
    }

    pub(crate) fn accept_provider_with_web_searches(
        self,
        actual: AiBudgetAmounts,
        web_search_calls: u64,
        resolution: &AiAgentRuleResolution,
    ) -> Result<Self, AiError> {
        self.add_provider(actual, resolution)?
            .add_web_searches(web_search_calls, resolution)
    }

    pub(crate) fn accept_tool_calls(
        mut self,
        call_count: usize,
        resolution: &AiAgentRuleResolution,
    ) -> Result<Self, AiError> {
        self.ensure_identity(resolution)?;
        self.steps = self
            .steps
            .checked_add(u64::try_from(call_count).map_err(|_| AiError::BudgetDenied)?)
            .ok_or(AiError::BudgetDenied)?;
        self.validate(resolution)
    }

    pub(crate) fn validate(mut self, resolution: &AiAgentRuleResolution) -> Result<Self, AiError> {
        self.ensure_identity(resolution)?;
        let constraints = resolution.rules().constraints();
        let elapsed = resolution
            .evaluated_at()
            .unix_timestamp()
            .checked_sub(self.started_at_unix.ok_or(AiError::BudgetDenied)?)
            .filter(|elapsed| *elapsed >= 0)
            .and_then(|elapsed| u64::try_from(elapsed).ok())
            .ok_or(AiError::BudgetDenied)?;
        let within = |value: u64, ceiling: Option<u64>| ceiling.is_none_or(|limit| value <= limit);
        if !constraints.enabled
            || !within(
                self.provider_calls,
                constraints.budget.maximum_provider_calls,
            )
            || !within(self.steps, constraints.budget.maximum_steps)
            || !within(elapsed, constraints.budget.maximum_duration_seconds)
            || !within(self.output_tokens, constraints.budget.maximum_output_tokens)
            || !within(
                self.cost_microunits,
                constraints.budget.maximum_cost_microunits,
            )
            || !within(self.tool_units, constraints.budget.maximum_tool_units)
            || !within(
                self.web_search_calls,
                constraints.budget.maximum_web_search_calls,
            )
            || !within(self.image_units, constraints.budget.maximum_image_units)
        {
            return Err(AiError::BudgetDenied);
        }
        Ok(self)
    }

    fn add_provider(
        mut self,
        amounts: AiBudgetAmounts,
        resolution: &AiAgentRuleResolution,
    ) -> Result<Self, AiError> {
        if amounts.runs != 1 {
            return Err(AiError::BudgetDenied);
        }
        self.ensure_identity(resolution)?;
        self.provider_calls = self
            .provider_calls
            .checked_add(1)
            .ok_or(AiError::BudgetDenied)?;
        self.steps = self.steps.checked_add(1).ok_or(AiError::BudgetDenied)?;
        self.output_tokens = self
            .output_tokens
            .checked_add(amounts.output_tokens)
            .ok_or(AiError::BudgetDenied)?;
        self.cost_microunits = self
            .cost_microunits
            .checked_add(amounts.cost_microunits)
            .ok_or(AiError::BudgetDenied)?;
        self.tool_units = self
            .tool_units
            .checked_add(amounts.tool_units)
            .ok_or(AiError::BudgetDenied)?;
        self.image_units = self
            .image_units
            .checked_add(amounts.image_units)
            .ok_or(AiError::BudgetDenied)?;
        self.validate(resolution)
    }

    fn add_web_searches(
        mut self,
        calls: u64,
        resolution: &AiAgentRuleResolution,
    ) -> Result<Self, AiError> {
        self.web_search_calls = self
            .web_search_calls
            .checked_add(calls)
            .ok_or(AiError::BudgetDenied)?;
        self.validate(resolution)
    }

    fn ensure_identity(&mut self, resolution: &AiAgentRuleResolution) -> Result<(), AiError> {
        let evaluated_at = resolution.evaluated_at().unix_timestamp();
        match self.started_at_unix {
            Some(started_at) if started_at > evaluated_at => Err(AiError::BudgetDenied),
            Some(_) => Ok(()),
            None if self.provider_calls == 0
                && self.steps == 0
                && self.output_tokens == 0
                && self.cost_microunits == 0
                && self.tool_units == 0
                && self.web_search_calls == 0
                && self.image_units == 0 =>
            {
                self.started_at_unix = Some(evaluated_at);
                Ok(())
            }
            None => Err(AiError::BudgetDenied),
        }
    }
}
