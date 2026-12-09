use crate::AiError;

/// Deployment hard bounds for immutable pricing-catalog administration.
///
/// These limits constrain what GraphQL administrators may append. They do not
/// authorize access, select a model, prove provider billing, or grant budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiPricingCatalogManagementLimits {
    maximum_fixed_call_microunits: u64,
    maximum_token_rate_microunits_per_million: u64,
    maximum_builtin_tool_microunits_per_call: u64,
    maximum_versions_per_route: usize,
}

impl AiPricingCatalogManagementLimits {
    /// Creates validated deployment pricing bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the version cap is in
    /// `1..=100`. Zero-valued rate ceilings are permitted for deployments that
    /// intentionally allow only explicit free-pricing entries.
    pub fn new(
        maximum_fixed_call_microunits: u64,
        maximum_token_rate_microunits_per_million: u64,
        maximum_versions_per_route: usize,
    ) -> Result<Self, AiError> {
        if !(1..=100).contains(&maximum_versions_per_route) {
            return Err(AiError::InvalidConfiguration(
                "invalid pricing-catalog management limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_fixed_call_microunits,
            maximum_token_rate_microunits_per_million,
            maximum_builtin_tool_microunits_per_call: 0,
            maximum_versions_per_route,
        })
    }

    /// Enables administrator-supplied provider built-in rates up to one
    /// deployment hard ceiling per completed call.
    #[must_use]
    pub const fn with_maximum_builtin_tool_microunits_per_call(
        mut self,
        maximum_builtin_tool_microunits_per_call: u64,
    ) -> Self {
        self.maximum_builtin_tool_microunits_per_call = maximum_builtin_tool_microunits_per_call;
        self
    }

    /// Greatest fixed-call microunit rate an administrator may append.
    pub const fn maximum_fixed_call_microunits(self) -> u64 {
        self.maximum_fixed_call_microunits
    }

    /// Greatest per-million-token microunit rate an administrator may append.
    pub const fn maximum_token_rate_microunits_per_million(self) -> u64 {
        self.maximum_token_rate_microunits_per_million
    }

    /// Greatest per-call built-in rate an administrator may append.
    pub const fn maximum_builtin_tool_microunits_per_call(self) -> u64 {
        self.maximum_builtin_tool_microunits_per_call
    }

    /// Maximum immutable versions retained for one exact route.
    pub const fn maximum_versions_per_route(self) -> usize {
        self.maximum_versions_per_route
    }
}
