//! Immutable integer-only provider pricing contracts.

use agql_auth::AuthPrincipal;
use async_graphql::{InputObject, SimpleObject};
use async_trait::async_trait;
use uuid::Uuid;

use crate::{AiBudgetAmounts, AiError, AiProviderKindInput, AiScope, AiScopeInput, ProviderKind};

/// Immutable pricing catalog entry exposed to authorized administrators.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiPricingPolicyView {
    /// Persistent pricing version ID.
    pub id: Uuid,
    /// Globally unique exact version reference stored on budget reservations.
    pub version_reference: String,
    /// Exact scope kind.
    pub scope_kind: String,
    /// Exact scope ID.
    pub scope_id: String,
    /// Optional tenant boundary.
    pub tenant_id: Option<String>,
    /// Stable provider family.
    pub provider_kind: String,
    /// Exact provider or logical model.
    pub provider_model: String,
    /// Fixed deployment-defined microunits charged per call.
    pub fixed_call_microunits: i64,
    /// Non-cached input-token microunits per one million tokens.
    pub input_microunits_per_million: i64,
    /// Cached input-token microunits per one million tokens.
    pub cached_input_microunits_per_million: i64,
    /// Output-token microunits per one million tokens.
    pub output_microunits_per_million: i64,
    /// Provider-hosted web-search microunits per completed call.
    pub web_search_microunits_per_call: i64,
    /// Provider-hosted file-search microunits per completed call.
    pub file_search_microunits_per_call: i64,
    /// Immutable creation time in Unix seconds.
    pub created_at: i64,
}

/// Integer-only per-category cost breakdown computed from an immutable
/// [`AiPricingPolicyView`].
///
/// All monetary values are integer microunits using the same conservative
/// ceiling-division rounding as [`crate::OrmAiPricingService`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct AiPricingCostBreakdown {
    /// Fixed per-call microunits.
    pub fixed_call_microunits: u64,
    /// Uncached input-token microunits.
    pub uncached_input_microunits: u64,
    /// Cached input-token microunits.
    pub cached_input_microunits: u64,
    /// Output-token microunits (covers standard plus reasoning output tokens).
    pub output_microunits: u64,
    /// Provider-hosted web-search microunits.
    pub web_search_microunits: u64,
    /// Provider-hosted file-search microunits.
    pub file_search_microunits: u64,
    /// Total settled microunits across all categories.
    pub total_cost_microunits: u64,
    /// Microunits saved by cached input tokens relative to the uncached input
    /// rate.
    pub cache_savings_microunits: u64,
}

impl AiPricingPolicyView {
    /// Computes the integer microunits saved by `cached_input_tokens` relative
    /// to charging those same tokens at `input_microunits_per_million`.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when the policy contains
    /// negative rates, when `cached_input_microunits_per_million` exceeds
    /// `input_microunits_per_million`, or on integer arithmetic overflow.
    pub fn estimate_cache_savings_microunits(
        &self,
        cached_input_tokens: u64,
    ) -> Result<u64, AiError> {
        let input_rate = u64::try_from(self.input_microunits_per_million).map_err(|_| {
            AiError::InvalidConfiguration("negative stored pricing rate".to_owned())
        })?;
        let cached_rate =
            u64::try_from(self.cached_input_microunits_per_million).map_err(|_| {
                AiError::InvalidConfiguration("negative stored pricing rate".to_owned())
            })?;
        if cached_rate > input_rate {
            return Err(AiError::InvalidConfiguration(
                "cached input rate exceeds uncached input rate".to_owned(),
            ));
        }
        let uncached_cost = price_tokens_per_million(cached_input_tokens, input_rate)?;
        let cached_cost = price_tokens_per_million(cached_input_tokens, cached_rate)?;
        Ok(uncached_cost.saturating_sub(cached_cost))
    }

    /// Computes a per-category integer microunit cost breakdown and cache
    /// savings for one provider call under this immutable pricing version.
    ///
    /// `total_input_tokens` includes `cached_input_tokens` (`cached_input_tokens
    /// <= total_input_tokens`).
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] when `cached_input_tokens >
    /// total_input_tokens`, or [`AiError::InvalidConfiguration`] for negative
    /// rates, inverted cache rates, or arithmetic overflow.
    pub fn estimate_cost_breakdown(
        &self,
        total_input_tokens: u64,
        cached_input_tokens: u64,
        total_output_tokens: u64,
        web_search_calls: u64,
        file_search_calls: u64,
    ) -> Result<AiPricingCostBreakdown, AiError> {
        let uncached_input_tokens = total_input_tokens
            .checked_sub(cached_input_tokens)
            .ok_or_else(|| {
                AiError::InvalidInput("cached input tokens exceed total input tokens".to_owned())
            })?;
        let fixed_call_microunits = u64::try_from(self.fixed_call_microunits).map_err(|_| {
            AiError::InvalidConfiguration("negative stored pricing rate".to_owned())
        })?;
        let input_rate = u64::try_from(self.input_microunits_per_million).map_err(|_| {
            AiError::InvalidConfiguration("negative stored pricing rate".to_owned())
        })?;
        let cached_rate =
            u64::try_from(self.cached_input_microunits_per_million).map_err(|_| {
                AiError::InvalidConfiguration("negative stored pricing rate".to_owned())
            })?;
        let output_rate = u64::try_from(self.output_microunits_per_million).map_err(|_| {
            AiError::InvalidConfiguration("negative stored pricing rate".to_owned())
        })?;
        let web_search_rate = u64::try_from(self.web_search_microunits_per_call).map_err(|_| {
            AiError::InvalidConfiguration("negative stored pricing rate".to_owned())
        })?;
        let file_search_rate =
            u64::try_from(self.file_search_microunits_per_call).map_err(|_| {
                AiError::InvalidConfiguration("negative stored pricing rate".to_owned())
            })?;
        if cached_rate > input_rate {
            return Err(AiError::InvalidConfiguration(
                "cached input rate exceeds uncached input rate".to_owned(),
            ));
        }

        let uncached_input_microunits =
            price_tokens_per_million(uncached_input_tokens, input_rate)?;
        let cached_input_microunits = price_tokens_per_million(cached_input_tokens, cached_rate)?;
        let output_microunits = price_tokens_per_million(total_output_tokens, output_rate)?;
        let web_search_microunits =
            web_search_calls
                .checked_mul(web_search_rate)
                .ok_or_else(|| {
                    AiError::InvalidConfiguration("pricing arithmetic overflow".to_owned())
                })?;
        let file_search_microunits =
            file_search_calls
                .checked_mul(file_search_rate)
                .ok_or_else(|| {
                    AiError::InvalidConfiguration("pricing arithmetic overflow".to_owned())
                })?;
        let total_cost_microunits = fixed_call_microunits
            .checked_add(uncached_input_microunits)
            .and_then(|value| value.checked_add(cached_input_microunits))
            .and_then(|value| value.checked_add(output_microunits))
            .and_then(|value| value.checked_add(web_search_microunits))
            .and_then(|value| value.checked_add(file_search_microunits))
            .ok_or_else(|| {
                AiError::InvalidConfiguration("pricing arithmetic overflow".to_owned())
            })?;
        let cache_savings_microunits =
            self.estimate_cache_savings_microunits(cached_input_tokens)?;

        Ok(AiPricingCostBreakdown {
            fixed_call_microunits,
            uncached_input_microunits,
            cached_input_microunits,
            output_microunits,
            web_search_microunits,
            file_search_microunits,
            total_cost_microunits,
            cache_savings_microunits,
        })
    }
}

pub(crate) fn price_tokens_per_million(units: u64, rate: u64) -> Result<u64, AiError> {
    const RATE_DENOMINATOR: u64 = 1_000_000;
    if units == 0 || rate == 0 {
        return Ok(0);
    }
    units
        .checked_mul(rate)
        .and_then(|value| value.checked_add(RATE_DENOMINATOR - 1))
        .map(|value| value / RATE_DENOMINATOR)
        .ok_or_else(|| AiError::InvalidConfiguration("pricing arithmetic overflow".to_owned()))
}

/// Creates one immutable pricing version.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct CreateAiPricingPolicyInput {
    /// Exact owning scope.
    pub scope: AiScopeInput,
    /// Provider family.
    pub provider_kind: AiProviderKindInput,
    /// Exact provider or logical model.
    pub provider_model: String,
    /// Fixed deployment-defined microunits charged per call.
    pub fixed_call_microunits: i64,
    /// Non-cached input-token microunits per one million tokens.
    pub input_microunits_per_million: i64,
    /// Cached input-token microunits per one million tokens. This must be no
    /// greater than the ordinary input rate so estimates remain conservative.
    pub cached_input_microunits_per_million: i64,
    /// Output-token microunits per one million tokens.
    pub output_microunits_per_million: i64,
    /// Provider-hosted web-search microunits per completed call.
    pub web_search_microunits_per_call: i64,
    /// Provider-hosted file-search microunits per completed call.
    pub file_search_microunits_per_call: i64,
}

/// Provider-hosted built-in whose completed calls have an exact unit price.
///
/// This type identifies a pricing dimension only. It does not enable the
/// built-in, authorize provider egress, or prove that a provider call ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum AiPricedBuiltinToolKind {
    /// Provider-hosted web search.
    WebSearch,
    /// Provider-hosted search over an already-authorized file store.
    FileSearch,
}

/// Exact immutable pricing quote request used before budget reservation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiPricingQuoteRequest {
    /// Exact application scope.
    pub scope: AiScope,
    /// Provider family.
    pub provider_kind: ProviderKind,
    /// Exact provider or logical model.
    pub provider_model: String,
    /// Exact immutable pricing version reference.
    pub version_reference: String,
    /// Conservative total input-token estimate.
    pub input_tokens: u64,
    /// Requested maximum output tokens.
    pub output_tokens: u64,
    /// Distinct billable built-ins enabled on the exact model request.
    pub builtin_tools: Vec<AiPricedBuiltinToolKind>,
    /// Shared provider-enforced ceiling across the enabled built-ins.
    ///
    /// Use the same value as `maximum_builtin_tool_calls` on the exact
    /// [`crate::ModelRequest`]. A zero value is valid only when
    /// `builtin_tools` is empty.
    pub maximum_builtin_tool_calls: u64,
}

/// Authenticated immutable pricing catalog management.
#[async_trait]
pub trait AiPricingCatalogService: Send + Sync {
    /// Lists at most 100 immutable versions for one exact scope/provider/model.
    ///
    /// # Errors
    ///
    /// Returns an error for denied access, invalid scope/model, corrupt stored
    /// bindings, an excessive result set, or persistence failure.
    async fn pricing_policies(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        provider_kind: AiProviderKindInput,
        provider_model: String,
    ) -> Result<Vec<AiPricingPolicyView>, AiError>;

    /// Creates one immediately effective immutable pricing version.
    ///
    /// # Errors
    ///
    /// Returns an error unless current recent-MFA administration, exact scope,
    /// model/rate bounds, per-route cardinality, persistence, and atomic audit
    /// all succeed.
    async fn create_pricing_policy(
        &self,
        principal: &AuthPrincipal,
        input: CreateAiPricingPolicyInput,
    ) -> Result<AiPricingPolicyView, AiError>;
}

/// Exact-version conservative budget quote service.
#[async_trait]
pub trait AiPricingQuoteService: Send + Sync {
    /// Prices pre-transport token and supported built-in ceilings under one
    /// exact immutable version.
    ///
    /// The quote assumes every input token is non-cached and every permitted
    /// built-in call uses the greatest enabled per-call rate, ensuring the
    /// result remains conservative.
    ///
    /// # Errors
    ///
    /// Returns an error for an unknown/swapped scope, provider, model, version,
    /// invalid input, corrupt catalog row, or arithmetic/storage overflow.
    async fn quote(&self, request: AiPricingQuoteRequest) -> Result<AiBudgetAmounts, AiError>;
}
