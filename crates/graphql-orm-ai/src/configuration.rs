//! Redacted GraphQL-managed AI configuration contracts.

mod access;
mod endpoints;
mod inputs;
mod roots;
mod service;
mod views;

pub use access::{AiConfigurationAccessPolicy, AiConfigurationAction};
#[cfg(any(
    feature = "provider-openai-core",
    feature = "provider-anthropic-core",
    feature = "provider-xai-core",
    feature = "provider-ollama-core",
    feature = "provider-openai-compatible-core",
    feature = "provider-chat-completions-core"
))]
pub(crate) use endpoints::provider_endpoint_is_loopback;
pub use endpoints::{AiProviderDnsResolver, AiProviderEndpointPolicy, AiProviderKindInput};
pub(crate) use endpoints::{
    ProviderEndpointError, ProviderEndpointPathContract, parse_provider_endpoint,
    provider_endpoint_permitted,
};
pub use inputs::{
    AiBudgetIntervalInput, AiContentProtectionModeInput, AiOpenAiCompatibleProfileInput,
    ReclaimAiBudgetReservationInput, RemoveAiProviderCredentialInput,
    SetAiContentProtectionPolicyInput, SetAiProviderCredentialInput, SetAiRetentionPolicyInput,
    UpsertAiBudgetPolicyInput, UpsertAiProviderProfileInput,
};
pub use roots::{AiConfigurationMutationRoot, AiConfigurationQueryRoot};
pub use service::AiConfigurationService;
pub use views::{
    AiBudgetPolicyCapacityView, AiBudgetPolicyView, AiBudgetReservationCapacityView,
    AiBudgetScopeCapacityView, AiContentProtectionPolicyView, AiOpenAiCompatibleProfileView,
    AiProviderProfileView, AiRetentionPolicyView,
};
