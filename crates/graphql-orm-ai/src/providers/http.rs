//! Shared HTTP client construction for provider adapters.
//!
//! The TLS stack is chosen at compile time by exactly one `provider-tls-*`
//! feature. With `provider-tls-ring` the client is built from an explicit
//! `ring` crypto provider and the platform certificate verifier, so the
//! process-wide default rustls provider is neither read nor installed.

mod body;
mod client;
mod dns;
#[cfg(any(
    feature = "provider-anthropic-core",
    feature = "provider-openai-core",
    feature = "provider-xai-core",
    feature = "provider-openai-compatible-core",
    feature = "provider-chat-completions-core"
))]
mod headers;
#[cfg(any(
    feature = "provider-openai-core",
    feature = "provider-anthropic-core",
    feature = "provider-xai-core",
    feature = "provider-openai-compatible-core",
    feature = "provider-chat-completions-core"
))]
mod model_echo;
mod tls;

#[cfg(test)]
mod connect_timeout_tests;
#[cfg(all(
    test,
    any(
        feature = "provider-openai-core",
        feature = "provider-anthropic-core",
        feature = "provider-xai-core",
        feature = "provider-openai-compatible-core",
        feature = "provider-chat-completions-core"
    )
))]
mod model_echo_tests;
#[cfg(test)]
mod proxy_environment_tests;
#[cfg(all(test, feature = "provider-tls-ring"))]
mod tests;

pub(crate) use body::{
    HTTP_ENTITY_REFERENCE_DELIVERY_AGE, PreparedHttpBody, validate_entity_reference_delivery_age,
};
pub(crate) use client::{ProviderProxy, provider_client};
pub(crate) use dns::classify_transport_error;
#[cfg(any(
    feature = "provider-ollama-core",
    feature = "provider-chat-completions-core"
))]
pub(crate) use dns::validate_literal_endpoint_address;
#[cfg(any(
    feature = "provider-anthropic-core",
    feature = "provider-openai-core",
    feature = "provider-xai-core",
    feature = "provider-openai-compatible-core",
))]
pub(crate) use dns::validate_literal_endpoint_str;
#[cfg(any(
    feature = "provider-openai-core",
    feature = "provider-xai-core",
    feature = "provider-openai-compatible-core",
    feature = "provider-chat-completions-core"
))]
pub(crate) use headers::sensitive_bearer_secret;
#[cfg(feature = "provider-anthropic-core")]
pub(crate) use headers::sensitive_header_secret;
#[cfg(any(
    feature = "provider-openai-core",
    feature = "provider-anthropic-core",
    feature = "provider-xai-core",
    feature = "provider-openai-compatible-core",
    feature = "provider-chat-completions-core"
))]
pub(crate) use model_echo::echoed_model_matches;
