//! Native OpenAI Responses API adapter.

#[cfg(feature = "provider-openai-core")]
mod background;
mod config;
mod constants;
#[cfg(feature = "provider-openai-core")]
mod deletion;
mod normalizer;
mod provider;
mod request;
mod transport;

#[cfg(all(test, feature = "provider-openai-core"))]
mod tests_background;
#[cfg(all(test, feature = "provider-openai-core"))]
mod tests_deletion;
#[cfg(all(test, feature = "provider-openai-core"))]
mod tests_normalizer;
#[cfg(all(test, feature = "provider-openai-core"))]
mod tests_request_mapping;
#[cfg(all(test, feature = "provider-openai-core"))]
mod tests_streaming_and_transport;
#[cfg(all(test, feature = "provider-openai-core"))]
mod tests_support;

#[cfg(feature = "provider-openai-compatible-core")]
pub(super) use config::CompatibleRouteBinding;
pub use config::OpenAiProviderConfig;
#[cfg(feature = "provider-openai-core")]
pub use deletion::{
    OpenAiFileDeletionService, OpenAiStoredResponseDeletion, OpenAiStoredResponseDeletionService,
};
pub use provider::OpenAiProvider;
