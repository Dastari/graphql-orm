//! Native deployment-authorized Ollama chat adapter.

mod config;
mod constants;
mod normalizer;
mod provider;
mod request;

#[cfg(test)]
mod tests_normalizer;
#[cfg(test)]
mod tests_request_mapping;
#[cfg(test)]
mod tests_streaming_and_transport;
#[cfg(test)]
mod tests_support;

pub use config::OllamaProviderConfig;
pub use provider::OllamaProvider;
