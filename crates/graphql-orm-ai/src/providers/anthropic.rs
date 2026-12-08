//! Native Anthropic Messages API adapter.

mod config;
mod constants;
mod normalizer;
mod provider;
mod request;
mod transport;

#[cfg(test)]
mod tests_normalizer;
#[cfg(test)]
mod tests_request_and_config;
#[cfg(test)]
mod tests_support;
#[cfg(test)]
mod tests_transport;

pub use config::AnthropicProviderConfig;
pub use provider::AnthropicProvider;
