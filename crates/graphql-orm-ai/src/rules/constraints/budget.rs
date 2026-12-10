use serde::{Deserialize, Serialize};

use crate::AiError;

/// Optional run ceilings contributed by one rule layer.
///
/// `None` means that this layer adds no ceiling for that dimension; it never
/// removes a ceiling established by the deployment or a broader layer. A
/// value of zero explicitly permits no capacity in that dimension.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiRuleBudgetCeilings {
    /// Maximum model/tool steps.
    pub maximum_steps: Option<u64>,
    /// Maximum wall-clock duration in seconds.
    pub maximum_duration_seconds: Option<u64>,
    /// Maximum total output tokens.
    pub maximum_output_tokens: Option<u64>,
    /// Maximum deployment-defined cost in microunits.
    pub maximum_cost_microunits: Option<u64>,
    /// Maximum provider calls.
    pub maximum_provider_calls: Option<u64>,
    /// Maximum provider/application tool units.
    pub maximum_tool_units: Option<u64>,
    /// Maximum completed provider-hosted web searches across one run.
    #[serde(default)]
    pub maximum_web_search_calls: Option<u64>,
    /// Maximum image units.
    pub maximum_image_units: Option<u64>,
}

impl AiRuleBudgetCeilings {
    pub(super) fn validate(&self) -> Result<(), AiError> {
        if self.maximum_steps.is_some_and(|value| value > 10_000)
            || self
                .maximum_duration_seconds
                .is_some_and(|value| value > 604_800)
            || self
                .maximum_output_tokens
                .is_some_and(|value| value > 100_000_000)
            || self
                .maximum_cost_microunits
                .is_some_and(|value| value > 1_000_000_000_000_000)
            || self
                .maximum_provider_calls
                .is_some_and(|value| value > 10_000)
            || self
                .maximum_tool_units
                .is_some_and(|value| value > 1_000_000)
            || self
                .maximum_web_search_calls
                .is_some_and(|value| value > 10_000)
            || self
                .maximum_image_units
                .is_some_and(|value| value > 1_000_000)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid hierarchical rule budget ceilings".to_owned(),
            ));
        }
        Ok(())
    }

    pub(super) fn narrow(&self, other: &Self) -> Self {
        Self {
            maximum_steps: minimum_optional(self.maximum_steps, other.maximum_steps),
            maximum_duration_seconds: minimum_optional(
                self.maximum_duration_seconds,
                other.maximum_duration_seconds,
            ),
            maximum_output_tokens: minimum_optional(
                self.maximum_output_tokens,
                other.maximum_output_tokens,
            ),
            maximum_cost_microunits: minimum_optional(
                self.maximum_cost_microunits,
                other.maximum_cost_microunits,
            ),
            maximum_provider_calls: minimum_optional(
                self.maximum_provider_calls,
                other.maximum_provider_calls,
            ),
            maximum_tool_units: minimum_optional(self.maximum_tool_units, other.maximum_tool_units),
            maximum_web_search_calls: minimum_optional(
                self.maximum_web_search_calls,
                other.maximum_web_search_calls,
            ),
            maximum_image_units: minimum_optional(
                self.maximum_image_units,
                other.maximum_image_units,
            ),
        }
    }
}

fn minimum_optional(left: Option<u64>, right: Option<u64>) -> Option<u64> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    }
}

pub(super) fn budget_is_no_broader(
    value: &AiRuleBudgetCeilings,
    ceiling: &AiRuleBudgetCeilings,
) -> bool {
    let within = |value: Option<u64>, ceiling: Option<u64>| match (value, ceiling) {
        (None, _) | (Some(_), None) => true,
        (Some(value), Some(ceiling)) => value <= ceiling,
    };
    within(value.maximum_steps, ceiling.maximum_steps)
        && within(
            value.maximum_duration_seconds,
            ceiling.maximum_duration_seconds,
        )
        && within(value.maximum_output_tokens, ceiling.maximum_output_tokens)
        && within(
            value.maximum_cost_microunits,
            ceiling.maximum_cost_microunits,
        )
        && within(value.maximum_provider_calls, ceiling.maximum_provider_calls)
        && within(value.maximum_tool_units, ceiling.maximum_tool_units)
        && within(
            value.maximum_web_search_calls,
            ceiling.maximum_web_search_calls,
        )
        && within(value.maximum_image_units, ceiling.maximum_image_units)
}
