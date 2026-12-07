//! Authoritative provider usage observations and pricing settlement.

use async_trait::async_trait;

use crate::{AiBudgetAmounts, AiError, AiScope, ProviderKind};

/// Authoritative completed provider-hosted tool counts for one turn.
///
/// Counts come only from exact normalized start/completion pairs. They do not
/// count advertised, requested, started-only, or model-proposed tools.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AiProviderBuiltinUsage {
    pub(super) web_search_calls: u64,
    pub(super) file_search_calls: u64,
    pub(super) code_interpreter_calls: u64,
    pub(super) image_generation_calls: u64,
}

impl AiProviderBuiltinUsage {
    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) const fn test_usage(
        web_search_calls: u64,
        file_search_calls: u64,
        code_interpreter_calls: u64,
        image_generation_calls: u64,
    ) -> Self {
        Self {
            web_search_calls,
            file_search_calls,
            code_interpreter_calls,
            image_generation_calls,
        }
    }

    /// Completed provider-hosted web-search calls.
    pub const fn web_search_calls(self) -> u64 {
        self.web_search_calls
    }

    /// Completed provider-hosted file-search calls.
    pub const fn file_search_calls(self) -> u64 {
        self.file_search_calls
    }

    /// Completed provider-hosted code-interpreter calls.
    pub const fn code_interpreter_calls(self) -> u64 {
        self.code_interpreter_calls
    }

    /// Completed provider-hosted image-generation calls.
    pub const fn image_generation_calls(self) -> u64 {
        self.image_generation_calls
    }

    /// Total completed provider-hosted calls across all supported kinds.
    pub const fn total_calls(self) -> u64 {
        self.web_search_calls
            .saturating_add(self.file_search_calls)
            .saturating_add(self.code_interpreter_calls)
            .saturating_add(self.image_generation_calls)
    }

    pub(super) fn record(&mut self, kind: &str) -> Result<(), AiError> {
        let counter = match kind {
            "web_search" => &mut self.web_search_calls,
            "file_search" => &mut self.file_search_calls,
            "code_interpreter" => &mut self.code_interpreter_calls,
            "image_generation" => &mut self.image_generation_calls,
            _ => return Err(AiError::ProviderFailed),
        };
        *counter = counter.checked_add(1).ok_or(AiError::ProviderFailed)?;
        Ok(())
    }
}

/// Authoritative provider usage observation requiring deployment pricing/unit
/// settlement before budget commit.
#[derive(Clone, Debug)]
pub struct AiProviderUsageObservation {
    pub(super) scope: AiScope,
    pub(super) provider_kind: ProviderKind,
    pub(super) model: String,
    pub(super) pricing_policy_version: String,
    pub(super) input_tokens: u64,
    pub(super) output_tokens: u64,
    pub(super) cached_input_tokens: u64,
    pub(super) builtin_usage: AiProviderBuiltinUsage,
    pub(super) tool_result_image_units: u64,
}

impl AiProviderUsageObservation {
    #[cfg(feature = "provider-openai-core")]
    pub(crate) fn for_background_response(
        scope: AiScope,
        model: impl Into<String>,
        pricing_policy_version: impl Into<String>,
        usage: crate::ProviderBackgroundUsage,
    ) -> Self {
        Self {
            scope,
            provider_kind: ProviderKind::OpenAi,
            model: model.into(),
            pricing_policy_version: pricing_policy_version.into(),
            input_tokens: usage.input_tokens(),
            output_tokens: usage.output_tokens(),
            cached_input_tokens: usage.cached_input_tokens(),
            builtin_usage: AiProviderBuiltinUsage::default(),
            tool_result_image_units: 0,
        }
    }

    #[cfg(all(test, feature = "sqlite"))]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn test_observation(
        scope: AiScope,
        provider_kind: ProviderKind,
        model: impl Into<String>,
        pricing_policy_version: impl Into<String>,
        input_tokens: u64,
        output_tokens: u64,
        cached_input_tokens: u64,
        builtin_usage: AiProviderBuiltinUsage,
    ) -> Self {
        Self {
            scope,
            provider_kind,
            model: model.into(),
            pricing_policy_version: pricing_policy_version.into(),
            input_tokens,
            output_tokens,
            cached_input_tokens,
            builtin_usage,
            tool_result_image_units: 0,
        }
    }

    /// Exact application scope bound to the provider budget reservation.
    pub fn scope(&self) -> &AiScope {
        &self.scope
    }

    /// Provider family.
    pub fn provider_kind(&self) -> &ProviderKind {
        &self.provider_kind
    }

    /// Exact provider model.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Immutable pricing catalog/policy version selected by the plan.
    pub fn pricing_policy_version(&self) -> &str {
        &self.pricing_policy_version
    }

    /// Provider-reported total input tokens.
    pub const fn input_tokens(&self) -> u64 {
        self.input_tokens
    }

    /// Provider-reported output tokens.
    pub const fn output_tokens(&self) -> u64 {
        self.output_tokens
    }

    /// Provider-reported cached input tokens.
    pub const fn cached_input_tokens(&self) -> u64 {
        self.cached_input_tokens
    }

    /// Authoritative completed provider-hosted tool counts.
    pub const fn builtin_usage(&self) -> AiProviderBuiltinUsage {
        self.builtin_usage
    }

    /// SDK-derived number of actual typed tool-result images handed to the reviewed transport.
    /// The completed-effect output and this count cannot be supplied by provider/model JSON.
    /// Settlement must include these image units; ambiguous transport retains the uncertain
    /// turn reservation and never releases them as unused or reports authoritative zero usage.
    pub const fn tool_result_image_units(&self) -> u64 {
        self.tool_result_image_units
    }
}

/// Deployment-owned immutable pricing and billable-unit settlement.
///
/// Implementations normally resolve the exact reviewed pricing version from a
/// local catalog. They must never fetch model-selected pricing or silently use
/// a newer rate. Errors occur after the transport boundary, so the reservation
/// remains uncertain until authoritative settlement succeeds.
#[async_trait]
pub trait AiProviderUsageAccounting: Send + Sync {
    /// Computes complete actual budget dimensions for an authoritative
    /// provider usage observation.
    ///
    /// Returned input/output tokens must exactly match the observation and
    /// `runs` must equal one. Cost, image, and tool units may exceed the
    /// estimate and are committed truthfully.
    ///
    /// # Errors
    ///
    /// Returns an error when the pricing version/model is unknown, units or
    /// cost cannot be determined authoritatively, or arithmetic overflows.
    async fn settle(
        &self,
        observation: &AiProviderUsageObservation,
    ) -> Result<AiBudgetAmounts, AiError>;
}
