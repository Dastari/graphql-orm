use async_trait::async_trait;

use crate::persistence::AiPricingPolicyRecord;
use crate::{
    AiBudgetAmounts, AiError, AiPricedBuiltinToolKind, AiPricingQuoteRequest,
    AiPricingQuoteService, AiProviderBuiltinUsage, AiProviderUsageAccounting,
    AiProviderUsageObservation,
};

use super::service::OrmAiPricingService;
use super::validation::{normalize_model, require_route, validate_record, validate_scope};

#[async_trait]
impl AiPricingQuoteService for OrmAiPricingService {
    async fn quote(&self, mut request: AiPricingQuoteRequest) -> Result<AiBudgetAmounts, AiError> {
        validate_scope(&request.scope)?;
        request.provider_model = normalize_model(request.provider_model)?;
        validate_quote_builtins(&request)?;
        let record = self.exact_version(&request.version_reference).await?;
        require_route(
            &record,
            &request.scope,
            &request.provider_kind,
            &request.provider_model,
        )?;
        let token_cost = price_tokens(&record, request.input_tokens, 0, request.output_tokens)?;
        let builtin_cost = price_builtin_quote(
            &record,
            &request.builtin_tools,
            request.maximum_builtin_tool_calls,
        )?;
        Ok(AiBudgetAmounts {
            input_tokens: request.input_tokens,
            output_tokens: request.output_tokens,
            tool_units: request.maximum_builtin_tool_calls,
            image_units: 0,
            cost_microunits: token_cost.checked_add(builtin_cost).ok_or_else(|| {
                AiError::InvalidConfiguration("pricing arithmetic overflow".to_owned())
            })?,
            runs: 1,
        })
    }
}

#[async_trait]
impl AiProviderUsageAccounting for OrmAiPricingService {
    async fn settle(
        &self,
        observation: &AiProviderUsageObservation,
    ) -> Result<AiBudgetAmounts, AiError> {
        let builtin_usage = observation.builtin_usage();
        if builtin_usage.code_interpreter_calls() != 0
            || builtin_usage.image_generation_calls() != 0
        {
            return Err(AiError::InvalidConfiguration(
                "pricing cannot settle unsupported provider built-in units".to_owned(),
            ));
        }
        if observation.cached_input_tokens() > observation.input_tokens() {
            return Err(AiError::InvalidConfiguration(
                "provider cached input exceeds total input".to_owned(),
            ));
        }
        let model = normalize_model(observation.model().to_owned())?;
        let record = self
            .exact_version(observation.pricing_policy_version())
            .await?;
        require_route(
            &record,
            observation.scope(),
            observation.provider_kind(),
            &model,
        )?;
        let tool_units = builtin_usage
            .web_search_calls()
            .checked_add(builtin_usage.file_search_calls())
            .ok_or_else(|| {
                AiError::InvalidConfiguration("pricing arithmetic overflow".to_owned())
            })?;
        let token_cost = price_tokens(
            &record,
            observation.input_tokens(),
            observation.cached_input_tokens(),
            observation.output_tokens(),
        )?;
        let builtin_cost = price_builtin_actual(&record, builtin_usage)?;
        Ok(AiBudgetAmounts {
            input_tokens: observation.input_tokens(),
            output_tokens: observation.output_tokens(),
            tool_units,
            image_units: 0,
            cost_microunits: token_cost.checked_add(builtin_cost).ok_or_else(|| {
                AiError::InvalidConfiguration("pricing arithmetic overflow".to_owned())
            })?,
            runs: 1,
        })
    }
}

fn price_tokens(
    record: &AiPricingPolicyRecord,
    input_tokens: u64,
    cached_input_tokens: u64,
    output_tokens: u64,
) -> Result<u64, AiError> {
    let uncached_input_tokens = input_tokens
        .checked_sub(cached_input_tokens)
        .ok_or_else(|| {
            AiError::InvalidConfiguration("cached input exceeds total input".to_owned())
        })?;
    let fixed = stored_rate(record.fixed_call_microunits)?;
    let input = price_dimension(
        uncached_input_tokens,
        stored_rate(record.input_microunits_per_million)?,
    )?;
    let cached = price_dimension(
        cached_input_tokens,
        stored_rate(record.cached_input_microunits_per_million)?,
    )?;
    let output = price_dimension(
        output_tokens,
        stored_rate(record.output_microunits_per_million)?,
    )?;
    fixed
        .checked_add(input)
        .and_then(|value| value.checked_add(cached))
        .and_then(|value| value.checked_add(output))
        .ok_or_else(|| AiError::InvalidConfiguration("pricing arithmetic overflow".to_owned()))
}

fn validate_quote_builtins(request: &AiPricingQuoteRequest) -> Result<(), AiError> {
    let unique = request
        .builtin_tools
        .iter()
        .copied()
        .collect::<std::collections::BTreeSet<_>>();
    if unique.len() != request.builtin_tools.len()
        || request.builtin_tools.len() > 2
        || (request.builtin_tools.is_empty() && request.maximum_builtin_tool_calls != 0)
        || (!request.builtin_tools.is_empty()
            && !(1..=64).contains(&request.maximum_builtin_tool_calls))
    {
        return Err(AiError::InvalidInput(
            "invalid built-in pricing quote".to_owned(),
        ));
    }
    Ok(())
}

fn price_builtin_quote(
    record: &AiPricingPolicyRecord,
    kinds: &[AiPricedBuiltinToolKind],
    maximum_calls: u64,
) -> Result<u64, AiError> {
    let maximum_rate = kinds.iter().try_fold(0_u64, |maximum, kind| {
        Ok::<_, AiError>(maximum.max(priced_builtin_rate(record, *kind)?))
    })?;
    price_calls(maximum_calls, maximum_rate)
}

fn price_builtin_actual(
    record: &AiPricingPolicyRecord,
    usage: AiProviderBuiltinUsage,
) -> Result<u64, AiError> {
    let web_search = price_calls(
        usage.web_search_calls(),
        stored_rate(record.web_search_microunits_per_call)?,
    )?;
    let file_search = price_calls(
        usage.file_search_calls(),
        stored_rate(record.file_search_microunits_per_call)?,
    )?;
    web_search
        .checked_add(file_search)
        .ok_or_else(|| AiError::InvalidConfiguration("pricing arithmetic overflow".to_owned()))
}

fn priced_builtin_rate(
    record: &AiPricingPolicyRecord,
    kind: AiPricedBuiltinToolKind,
) -> Result<u64, AiError> {
    stored_rate(match kind {
        AiPricedBuiltinToolKind::WebSearch => record.web_search_microunits_per_call,
        AiPricedBuiltinToolKind::FileSearch => record.file_search_microunits_per_call,
    })
}

fn price_calls(calls: u64, rate: u64) -> Result<u64, AiError> {
    calls
        .checked_mul(rate)
        .ok_or_else(|| AiError::InvalidConfiguration("pricing arithmetic overflow".to_owned()))
}

/// Computes integer cache-savings microunits for `cached_input_tokens` against
/// one validated immutable pricing policy record.
pub(crate) fn compute_cache_savings_microunits(
    record: &AiPricingPolicyRecord,
    cached_input_tokens: u64,
) -> Result<u64, AiError> {
    validate_record(record)?;
    let input_rate = stored_rate(record.input_microunits_per_million)?;
    let cached_rate = stored_rate(record.cached_input_microunits_per_million)?;
    let uncached_cost = price_dimension(cached_input_tokens, input_rate)?;
    let cached_cost = price_dimension(cached_input_tokens, cached_rate)?;
    Ok(uncached_cost.saturating_sub(cached_cost))
}

fn price_dimension(units: u64, rate: u64) -> Result<u64, AiError> {
    crate::pricing::price_tokens_per_million(units, rate)
}

fn stored_rate(value: i64) -> Result<u64, AiError> {
    u64::try_from(value)
        .map_err(|_| AiError::InvalidConfiguration("negative stored pricing rate".to_owned()))
}
