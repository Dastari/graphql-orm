//! Configuration and OpenAI core-config translation for the native xAI
//! Responses adapter.

use std::time::Duration;

#[cfg(doc)]
use crate::ProviderRequestContext;
use crate::SecretRef;
use crate::providers::openai::OpenAiProviderConfig;

/// Native xAI adapter configuration.
///
/// Credential plaintext is resolved only immediately before transport. The
/// official xAI Responses endpoint is fixed by the adapter and cannot be
/// supplied through GraphQL, provider-profile data, or model input.
#[derive(Clone, Debug)]
pub struct XAiProviderConfig {
    /// Secret-store reference for one xAI API key.
    pub credential: SecretRef,
    /// Overall HTTP request and stream timeout.
    pub timeout: Duration,
    /// Whether xAI may retain response state for response-ID continuation.
    ///
    /// This defaults to false. Enabling it does not itself authorize
    /// retention; each call still requires the exact provider-response
    /// retention proof in [`ProviderRequestContext`].
    pub store_responses: bool,
    /// Require xAI to attest zero-data-retention on every response.
    ///
    /// This defaults to true. Setting it to false is an explicit deployment
    /// decision and does not itself authorize xAI's documented ordinary audit
    /// retention; the egress policy must still disclose and permit it.
    pub require_zero_data_retention: bool,
}

impl XAiProviderConfig {
    /// Creates secure defaults for xAI's official Responses endpoint.
    pub fn new(credential: SecretRef) -> Self {
        Self {
            credential,
            timeout: Duration::from_secs(120),
            store_responses: false,
            require_zero_data_retention: true,
        }
    }
}

pub(super) fn core_config(config: &XAiProviderConfig) -> OpenAiProviderConfig {
    OpenAiProviderConfig {
        credential: config.credential.clone(),
        organization: None,
        project: None,
        timeout: config.timeout,
        store_responses: config.store_responses,
        native_tool_search_models: std::collections::BTreeSet::new(),
        reasoning_effort_profiles: Vec::new(),
    }
}
