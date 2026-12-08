//! Configuration types for the native Anthropic Messages API adapter.

use std::time::Duration;

use crate::SecretRef;

/// Native Anthropic adapter configuration.
///
/// Credential plaintext is resolved only immediately before transport and is
/// never retained in this value. The API endpoint and version header are fixed
/// by the adapter rather than accepted from GraphQL or model input.
#[derive(Clone, Debug)]
pub struct AnthropicProviderConfig {
    /// Secret-store reference for one Anthropic API key.
    pub credential: SecretRef,
    /// Overall HTTP request and stream timeout.
    pub timeout: Duration,
}

impl AnthropicProviderConfig {
    /// Creates secure defaults for Anthropic's official Messages endpoint.
    pub fn new(credential: SecretRef) -> Self {
        Self {
            credential,
            timeout: Duration::from_secs(120),
        }
    }
}
